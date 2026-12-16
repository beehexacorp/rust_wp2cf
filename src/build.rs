// Step 4 — static build (replaces Astro). Usage: wp2cf build --out <workspace> [--preview]
// content/pages/**/*.html + content/_data/*.json + public/  →  dist/ (what the Cloudflare Worker serves).
// Each page = original <head> fragments + SEO tags, the theme shell, the page body. Also sitemap.xml, feed.xml, 404.html.
use crate::logmsg;
use crate::util::*;
use indexmap::IndexMap;
use regex::Regex;
use serde_json::{json, Value};

struct Ctx {
    fragments: serde_json::Map<String, Value>,
    shells: serde_json::Map<String, Value>,
    default_shell: (String, String),
    site: Value,
    preview: bool,
}

/// Re-add WordPress "current menu item" state for this page (stripped so shells dedupe).
fn mark_current(html: &str, permalink: &str) -> String {
    let re = Regex::new(&format!(r#"(<li[^>]*class=")([^"]*)("[^>]*>[ \t\n\x0B\x0C\r]*<a[^>]*href="{}")"#, regex::escape(permalink))).unwrap();
    re.replace_all(html, |m: &regex::Captures| format!("{}{} current-menu-item current_page_item{}", &m[1], &m[2], m[3].replacen("<a", "<a aria-current=\"page\"", 1)))
        .into_owned()
}
fn frag(ctx: &Ctx, ids: Option<&Value>) -> String {
    ids.and_then(|v| v.as_array())
        .map(|a| a.iter().map(|id| ctx.fragments.get(&vstr(Some(id))).map(|f| vstr(Some(f))).unwrap_or_default()).collect::<Vec<_>>().join("\n"))
        .unwrap_or_default()
}
fn attr(s: &str) -> String {
    esc_attr(s)
}

fn render(it: &IndexMap<String, Value>, ctx: &Ctx, no_shell: bool) -> String {
    let g = |k: &str| it.get(k);
    let (before, after) = if no_shell || truthy(g("fullBody")) {
        (String::new(), String::new())
    } else if let Some(sh) = g("shell").filter(|s| truthy(Some(s))).and_then(|s| ctx.shells.get(&vstr(Some(s)))) {
        (vstr(sh.get("before")), vstr(sh.get("after")))
    } else {
        ctx.default_shell.clone()
    };
    let permalink = vstr(g("permalink"));
    let title = esc_html(&vstr(g("title")));
    let fill = |h: &str| mark_current(h, &permalink).replace("<!--WP2CF-TITLE-->", &title);
    let html = format!("{}{}{}", fill(&before), vstr(g("body")), fill(&after));
    // Old query URLs of this page (/blogs/?query-9-page=2, /?p=12): a static host serves this page for them, so send
    // the visitor to where that content lives now. Keys = content params only, sorted (see util.rs).
    let mut alias = String::new();
    if let Some(qa) = g("queryAliases").filter(|v| truthy(Some(v))) {
        let j = json_encode(qa, &JsonOpts { pretty: false, unicode: false });
        alias = format!(
            "<script id=\"wp2cf-query-alias\">(function(m){{var q=location.search.slice(1).split('&').filter(function(x){{return /^(query-\\d+-page|paged|page|page_id|p|cat|tag|author|m|year|monthnum|day|cpage|e-page-[\\w-]+|product-page)=[\\w-]+$/.test(x)}}).sort().join('&');if(q&&m[q])location.replace(m[q]+location.hash)}})({})</script>",
            j
        );
    }
    let seo = match g("seo").filter(|v| truthy(Some(v))) {
        Some(s) => vstr(Some(s)),
        None => {
            let t = g("title").map(|t| vstr(Some(t))).filter(|_| g("title").map(|v| !v.is_null()).unwrap_or(false)).unwrap_or_else(|| vstr(ctx.site.get("name")));
            format!("<title>{}</title>", esc_html(&t))
        }
    };
    let lang = g("lang").filter(|v| !v.is_null()).map(|v| vstr(Some(v))).or_else(|| ctx.site.get("lang").filter(|v| !v.is_null()).map(|v| vstr(Some(v)))).unwrap_or_else(|| "en".into());
    format!(
        "<!doctype html>\n<html lang=\"{}\">\n<head>\n<meta charset=\"utf-8\" />\n{}{}{}\n{}\n</head>\n<body class=\"{}\">\n{}\n{}\n</body>\n</html>\n",
        attr(&lang),
        if alias.is_empty() { String::new() } else { format!("{}\n", alias) },
        if ctx.preview { "<meta name=\"robots\" content=\"noindex, nofollow\" />\n" } else { "" },
        seo,
        frag(ctx, g("head")),
        attr(&vstr(g("bodyClass"))),
        html,
        frag(ctx, g("foot")),
    )
}

pub fn run(a: &Args) -> i32 {
    let out = a.get("out").unwrap_or(".");
    let ws = workspace(&realpath_or(out));
    let preview = a.flag("preview") || std::env::var("PUBLIC_PREVIEW").map(|v| v == "1").unwrap_or(false);
    let dist = format!("{}/dist", ws.root);
    let site = read_json(&format!("{}/site.json", ws.data)).unwrap_or_else(|| fail("no content/_data/site.json — run export first", 1));
    let obj = |f: &str| read_json(&format!("{}/{}", ws.data, f)).and_then(|v| v.as_object().cloned()).unwrap_or_default();
    let shells = obj("shells.json");
    let fragments = obj("fragments.json");

    let mut items: Vec<IndexMap<String, Value>> = vec![];
    let pages_dir = format!("{}/pages", ws.content);
    for rel in list_files(&pages_dir).keys() {
        if !rel.ends_with(".html") {
            continue;
        }
        let raw = std::fs::read(format!("{}{}", pages_dir, rel)).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default();
        let (mut fm, body) = parse_frontmatter(&raw);
        if !truthy(fm.get("permalink")) {
            continue;
        }
        fm.insert("body".into(), json!(body.trim_end_matches('\n')));
        items.push(fm);
    }
    items.sort_by(|x, y| vstr(x.get("permalink")).as_bytes().cmp(vstr(y.get("permalink")).as_bytes()));

    // most used shell — for pages that have none (404, new pages)
    let mut counts: IndexMap<String, i64> = IndexMap::new();
    for i in &items {
        if truthy(i.get("shell")) {
            *counts.entry(vstr(i.get("shell"))).or_insert(0) += 1;
        }
    }
    let mut cv: Vec<(String, i64)> = counts.into_iter().collect();
    cv.sort_by(|a, b| b.1.cmp(&a.1)); // stable, like PHP arsort
    let default_shell = cv
        .first()
        .and_then(|(k, _)| shells.get(k))
        .map(|s| (vstr(s.get("before")), vstr(s.get("after"))))
        .unwrap_or_default();
    let ctx = Ctx { fragments, shells, default_shell, site: site.clone(), preview };

    rrmdir(&dist);
    let _ = std::fs::create_dir_all(&dist);
    copy_tree(&ws.public, &dist); // uploads, theme/plugin assets, _redirects, _headers

    for it in &items {
        let p = vstr(it.get("permalink"));
        let dir = p.trim_matches('/');
        write_file(&format!("{}/{}index.html", dist, if dir.is_empty() { String::new() } else { format!("{}/", dir) }), &render(it, &ctx, false));
    }

    // 404: reuse the head (theme CSS) of the homepage so it looks like the site
    let base_path = vstr(site.get("basePath"));
    let home = items.iter().find(|i| vstr(i.get("permalink")) == base_path).or(items.first());
    let name = vstr(site.get("name"));
    let hv = |k: &str| home.and_then(|h| h.get(k)).cloned().unwrap_or(Value::Null);
    let mut nf: IndexMap<String, Value> = IndexMap::new();
    nf.insert("permalink".into(), json!("/404/"));
    nf.insert("title".into(), json!(format!("404 – {}", name)));
    nf.insert("head".into(), if hv("head").is_null() { json!([]) } else { hv("head") });
    nf.insert("foot".into(), if hv("foot").is_null() { json!([]) } else { hv("foot") });
    nf.insert("lang".into(), hv("lang"));
    nf.insert("bodyClass".into(), json!("error404"));
    nf.insert("seo".into(), json!(format!("<title>{}</title><meta name=\"robots\" content=\"noindex\">", esc_html(&format!("404 – {}", name)))));
    nf.insert(
        "body".into(),
        json!(format!(
            "<section class=\"error-404 not-found\" style=\"padding:4rem 1rem;text-align:center\"><h1 class=\"page-title\">404</h1><p>Page not found.</p><p><a href=\"{}\">← {}</a></p></section>",
            attr(&base_path),
            esc_html(&name)
        )),
    );
    write_file(&format!("{}/404.html", dist), &render(&nf, &ctx, true));

    let origin = vstr(site.get("origin"));
    let abs_url = |p: &str| format!("{}{}", origin.trim_end_matches('/'), enc_path(p));
    // sitemap.xml: indexable, non-paginated, non-query pages
    let noindex = Regex::new(r#"(?i)<meta[^>]+name=["']robots["'][^>]+noindex"#).unwrap();
    let paged = Regex::new(r"/page/[0-9]+/?$").unwrap();
    let mut urls = vec![];
    for i in &items {
        let p = vstr(i.get("permalink"));
        if noindex.is_match(&vstr(i.get("seo"))) || truthy(i.get("queryOf")) || paged.is_match(&p) {
            continue;
        }
        let lm = [i.get("modified"), i.get("date")].into_iter().flatten().find(|v| !v.is_null()).map(|v| vstr(Some(v)));
        urls.push(format!(
            "<url><loc>{}</loc>{}</url>",
            esc_html(&abs_url(&p)),
            lm.map(|l| format!("<lastmod>{}</lastmod>", substr_bytes(&l, 10))).unwrap_or_default()
        ));
    }
    write_file(
        &format!("{}/sitemap.xml", dist),
        &format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n{}\n</urlset>\n", urls.join("\n")),
    );
    // feed.xml: 20 newest posts
    let mut posts: Vec<&IndexMap<String, Value>> = items.iter().filter(|i| vstr(i.get("kind")) == "post" && truthy(i.get("date"))).collect();
    posts.sort_by(|x, y| vstr(y.get("date")).as_bytes().cmp(vstr(x.get("date")).as_bytes()));
    let entries: Vec<String> = posts
        .iter()
        .take(20)
        .map(|p| {
            let l = abs_url(&vstr(p.get("permalink")));
            let t = parse_iso(&vstr(p.get("date"))).unwrap_or(0);
            format!(
                "<item><title>{}</title><link>{}</link><guid>{}</guid><pubDate>{} GMT</pubDate><description>{}</description></item>",
                esc_html(&vstr(p.get("title"))),
                l,
                l,
                gmdate_rfc(t),
                esc_html(&vstr(p.get("excerpt")))
            )
        })
        .collect();
    write_file(
        &format!("{}/feed.xml", dist),
        &format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\"><channel><title>{}</title><link>{}</link><description>{}</description>\n{}\n</channel></rss>\n",
            esc_html(&name),
            esc_html(&format!("{}{}", origin.trim_end_matches('/'), base_path)),
            esc_html(&vstr(site.get("description"))),
            entries.join("\n")
        ),
    );

    if preview {
        use std::io::Write;
        let ok = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(format!("{}/_headers", dist))
            .and_then(|mut f| f.write_all(b"\n/*\n  X-Robots-Tag: noindex, nofollow\n"));
        if ok.is_err() {
            fail(&format!("cannot write {}/_headers (preview noindex header)", dist), 1);
        }
    }
    logmsg!("built {} pages → {}{}", items.len(), dist, if preview { " (preview, noindex)" } else { "" });
    println!("{}", json_encode(&json!({"pages": items.len(), "dist": dist, "preview": preview}), &JsonOpts { pretty: false, unicode: false }));
    0
}
