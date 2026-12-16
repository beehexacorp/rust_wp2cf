// Step 1 — survey a public WordPress site. Usage: wp2cf survey <url> --out <workspace>
// Writes migration/survey.json: WordPress check, REST availability, counts, post types, permalinks, theme/plugins,
// sitemaps, risks. Exit codes: 0 = WordPress, surveyed · 3 = not WordPress (report printed) · 1 = homepage unreachable
use crate::dom;
use crate::http::{http_get, http_json};
use crate::logmsg;
use crate::util::*;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::{json, Value};

pub fn rest_url(rest: Option<&str>, origin: &str, route: &str, q: &str) -> Option<String> {
    let rest = rest?;
    if rest.contains("rest_route=") {
        return Some(format!("{}/?rest_route={}{}", origin, route, if q.is_empty() { String::new() } else { format!("&{}", q) }));
    }
    Some(format!("{}{}{}", rest.trim_end_matches('/'), route, if q.is_empty() { String::new() } else { format!("?{}", q) }))
}

pub fn run(args: &Args) -> i32 {
    let (Some(input), Some(out)) = (args.pos.first(), args.get("out")) else { fail("usage: survey <url> --out <dir>", 2) };
    let ws = workspace(out);
    let start = if input.starts_with("http") { input.clone() } else { format!("https://{}", input) };
    let home = http_get(&start, 2, None);
    if home.status == 0 {
        fail(&format!("homepage unreachable: {}", home.error), 1);
    }
    if !home.ok {
        fail(&format!("homepage HTTP {}", home.status), 1);
    }
    let u = parse_url(&home.url).unwrap_or_else(|| fail("bad homepage URL", 1));
    let origin = origin_of(&u); // after redirects
    let hosts = site_hosts(&origin);
    let html = home.text();
    let doc = dom::parse(&html);

    let api_link = dom::qs(&doc, r#"link[rel="https://api.w.org/"]"#).and_then(|e| dom::attr(&e, "href"));
    let mut rest: Option<String> = None;
    let mut rest_root = Value::Null;
    for c in [api_link.clone(), Some(format!("{}/wp-json/", origin)), Some(format!("{}/?rest_route=/", origin))].into_iter().flatten() {
        if c.is_empty() {
            continue;
        }
        if let Ok((d, _)) = http_json(&c) {
            if d.get("namespaces").is_some() {
                rest = Some(c);
                rest_root = d;
                break;
            }
        }
    }

    // ---------- Is this WordPress? Checked before anything else; a non-WordPress site stops here ----------
    let h = &home.headers;
    let gen = dom::qs(&doc, "meta[name=generator]").and_then(|e| dom::attr(&e, "content")).unwrap_or_default();
    let gen_is_wp = Regex::new(r"(?i)^WordPress(?-u:\b)").unwrap().is_match(&gen);
    let same_site = |needle: &str| -> bool {
        let r = Regex::new(&format!(r#"(?i)(?:src|href)=["']([^"']*{}[^"']*)["']"#, regex::escape(needle))).unwrap();
        let found = r.captures_iter(&html).any(|m| site_path(&m[1], &origin, &hosts).is_some());
        found
    };
    let namespaces: Vec<String> = rest_root.get("namespaces").and_then(|n| n.as_array()).map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    let signals: Vec<(&str, &str, bool)> = vec![
        ("WordPress REST API (wp/v2) answers", "strong", rest.is_some() && namespaces.iter().any(|n| n == "wp/v2")),
        ("<meta name=\"generator\"> says WordPress", "strong", gen_is_wp),
        ("REST discovery link (rel=\"https://api.w.org/\") in HTML or Link header", "strong", api_link.is_some() || h.get("link").map(|l| l.contains("api.w.org")).unwrap_or(false)),
        ("/wp-content/ assets served from this site", "medium", same_site("/wp-content/")),
        ("/wp-includes/ assets served from this site", "medium", same_site("/wp-includes/")),
        ("RSD / xmlrpc.php link or X-Pingback header", "medium", Regex::new(r"(?i)xmlrpc\.php").unwrap().is_match(&html) || h.contains_key("x-pingback")),
        ("WordPress emoji / block library scripts", "medium", Regex::new(r"wp-emoji-release|wp-block-library|wpemojiSettings").unwrap().is_match(&html)),
    ];
    let strong = signals.iter().any(|s| s.1 == "strong" && s.2);
    let medium = signals.iter().filter(|s| s.1 == "medium" && s.2).count();
    let is_wp = strong || medium >= 2;
    let mut hints: Vec<String> = vec![];
    for (name, pat) in [
        ("Shopify", r"cdn\.shopify\.com|Shopify\.theme"), ("Wix", r"static\.wixstatic\.com|wix-code"), ("Squarespace", r"static1\.squarespace\.com|Squarespace"),
        ("Webflow", r"data-wf-site|webflow\.js|assets\.website-files\.com"), ("Drupal", r"/sites/default/files/|Drupal\.settings|drupal\.js"),
        ("Joomla", r#"/media/jui/|/media/system/js/|content="Joomla"#), ("Ghost", r#"ghost-(?:url|portal)|content="Ghost"#), ("Next.js", r"__NEXT_DATA__|/_next/static/"),
        ("Nuxt", r"__NUXT__|/_nuxt/"), ("Gatsby", r"___gatsby"), ("Astro", r"/_astro/"), ("Hugo", r#"content="Hugo"#), ("Jekyll", r#"content="Jekyll"#),
        ("Magento", r#"/static/version\d+/frontend/|mage/cookies|"Magento_\w+/js/"#), ("PrestaShop", r"var prestashop\b|/modules/ps_\w+/"), ("HubSpot CMS", r"/_hcms/|hubspotusercontent|hs-sites\.com"), ("Framer", r"framerusercontent\.com"),
    ] {
        if Regex::new(pat).unwrap().is_match(&html) {
            hints.push(name.to_string());
        }
    }
    if !gen.is_empty() && !gen_is_wp {
        hints.insert(0, format!("generator: {}", gen));
    }
    let hints: Vec<String> = hints.into_iter().collect::<IndexSet<_>>().into_iter().collect();
    let wp_check = json!({
        "isWordPress": is_wp,
        "rule": "WordPress if at least 1 strong signal or 2 medium signals",
        "signals": signals.iter().map(|s| json!({"signal": s.0, "weight": s.1, "found": s.2})).collect::<Vec<_>>(),
        "otherPlatformHints": hints,
        "server": h.get("server"), "poweredBy": h.get("x-powered-by"),
        "finalUrl": home.url, "status": home.status,
    });
    if is_wp {
        let found: Vec<&str> = signals.iter().filter(|s| s.2).map(|s| s.0).collect();
        logmsg!("WordPress detected: {}", found.join("; "));
    } else {
        write_json(&ws.survey, &json!({"input": input, "homeUrl": home.url, "origin": origin, "surveyedAt": gmdate_c(now_epoch()), "isWordPress": false, "wordpressCheck": wp_check}));
        let mut lines = vec![
            String::new(),
            format!("wp2cf: {} is NOT a WordPress site — nothing was migrated.", origin),
            String::new(),
            format!("  URL checked : {} (HTTP {})", home.url, home.status),
            format!("  Rule        : {}", wp_check["rule"].as_str().unwrap()),
            "  Signals     :".into(),
        ];
        for s in &signals {
            lines.push(format!("  [{}] {:<6} {}", if s.2 { "x" } else { " " }, s.1, s.0));
        }
        let hs = wp_check["otherPlatformHints"].as_array().unwrap();
        lines.push(format!("  Looks like  : {}", if hs.is_empty() { "no known platform marker".to_string() } else { hs.iter().map(|x| x.as_str().unwrap()).collect::<Vec<_>>().join(", ") }));
        lines.push(format!(
            "  Server      : {}{}",
            h.get("server").map(|s| s.as_str()).unwrap_or("-"),
            h.get("x-powered-by").map(|p| format!(" / {}", p)).unwrap_or_default()
        ));
        lines.push(format!("  Report      : {}", ws.survey));
        lines.push(String::new());
        lines.push("wp2cf only migrates WordPress sites. If this is WordPress behind a proxy or with these markers removed,".into());
        lines.push("check that the homepage HTML or /wp-json/ is reachable without login.".into());
        lines.push(String::new());
        eprintln!("{}", lines.join("\n"));
        println!("{}", json_encode(&json!({"isWordPress": false, "wordpressCheck": wp_check}), &JsonOpts { pretty: true, unicode: false }));
        return 3;
    }

    let rest_s = rest.as_deref();
    let total = |route: &str| -> Value {
        let r = http_get(&rest_url(rest_s, &origin, route, "per_page=1").unwrap(), 4, Some("application/json"));
        if !r.ok {
            return json!({"error": r.status});
        }
        match r.headers.get("x-wp-total") {
            Some(t) => json!(t.trim().parse::<i64>().unwrap_or(0)),
            None => json!(-1),
        }
    };
    let mut counts = serde_json::Map::new();
    let mut types: Vec<Value> = vec![];
    let skip = ["attachment", "wp_block", "wp_template", "wp_template_part", "wp_navigation", "wp_font_family", "wp_font_face", "wp_global_styles", "nav_menu_item"];
    if rest.is_some() {
        match http_json(&rest_url(rest_s, &origin, "/wp/v2/types", "").unwrap()) {
            Ok((Value::Object(d), _)) => {
                for t in d.values() {
                    let slug = vstr(t.get("slug"));
                    if skip.contains(&slug.as_str()) {
                        continue;
                    }
                    types.push(json!({"slug": slug, "rest_base": t.get("rest_base"), "name": t.get("name"),
                        "hierarchical": t.get("hierarchical").cloned().unwrap_or(json!(false)), "viewable": t.get("viewable").cloned().unwrap_or(json!(true))}));
                }
            }
            _ => types = vec![json!({"slug": "post", "rest_base": "posts"}), json!({"slug": "page", "rest_base": "pages"})],
        }
        for t in &types {
            let rb = vstr(t.get("rest_base"));
            counts.insert(rb.clone(), total(&format!("/wp/v2/{}", rb)));
        }
        for r in ["categories", "tags", "users", "media", "comments"] {
            counts.insert(r.to_string(), total(&format!("/wp/v2/{}", r)));
        }
    }

    // Sitemaps (recursive)
    let mut sitemap_urls: IndexSet<String> = IndexSet::new();
    let mut sitemap_queries: IndexSet<String> = IndexSet::new();
    let mut sitemap_files: IndexSet<String> = IndexSet::new();
    let mut seen_sm: IndexSet<String> = IndexSet::new();
    let robots = http_get(&format!("{}/robots.txt", origin), 2, None);
    let mut roots: Vec<String> = Regex::new(r"(?im)^sitemap:[ \t]*(\S+)").unwrap().captures_iter(&robots.text()).map(|m| m[1].to_string()).collect();
    roots.extend([format!("{}/wp-sitemap.xml", origin), format!("{}/sitemap_index.xml", origin), format!("{}/sitemap.xml", origin)]);
    let loc_re = Regex::new(r"<loc>\s*(?:<!\[CDATA\[)?\s*([^<\]]+?)\s*(?:\]\]>)?\s*</loc>").unwrap();
    fn walk(url: &str, depth: u32, st: &mut (IndexSet<String>, IndexSet<String>, IndexSet<String>, IndexSet<String>), origin: &str, hosts: &[String], loc_re: &Regex) {
        if st.0.contains(url) || depth > 3 {
            return;
        }
        st.0.insert(url.to_string());
        let r = http_get(url, 2, None);
        let body = r.text();
        if !r.ok || !(body.contains("<urlset") || body.contains("<sitemapindex")) {
            return;
        }
        st.1.insert(url.to_string());
        let locs: Vec<String> = loc_re.captures_iter(&body).map(|m| m[1].replace("&amp;", "&")).collect();
        if body.contains("<sitemapindex") {
            for l in locs {
                walk(&l, depth + 1, st, origin, hosts, loc_re);
            }
        } else {
            for l in locs {
                if let Some(q) = query_path(&l, origin, hosts) {
                    st.3.insert(q.from);
                } else if let Some(p) = site_path(&l, origin, hosts) {
                    st.2.insert(p);
                }
            }
        }
    }
    let mut st = (seen_sm, sitemap_files, sitemap_urls, sitemap_queries);
    for s in &roots {
        walk(s, 0, &mut st, &origin, &hosts, &loc_re);
    }
    (seen_sm, sitemap_files, sitemap_urls, sitemap_queries) = st;
    let _ = seen_sm;

    // Theme + plugin fingerprints
    let uniq = |pat: &str| -> Vec<String> {
        Regex::new(pat).unwrap().captures_iter(&html).map(|m| m[1].to_string()).collect::<IndexSet<_>>().into_iter().collect()
    };
    let theme = uniq(r#"/wp-content/themes/([^/'"]+)/"#);
    let plugins = uniq(r#"/wp-content/plugins/([^/'"]+)/"#);
    let body_class = dom::qs(&doc, "body").and_then(|b| dom::attr(&b, "class")).unwrap_or_default();
    let front_page_id = Regex::new(r"(?-u:\b)page-id-(\d+)(?-u:\b)").unwrap().captures(&body_class).and_then(|m| m[1].parse::<i64>().ok());

    let mut sample_post: Option<String> = None;
    if rest.is_some() {
        if let Ok((d, _)) = http_json(&rest_url(rest_s, &origin, "/wp/v2/posts", "per_page=1&_fields=link").unwrap()) {
            sample_post = d.get(0).and_then(|x| x.get("link")).and_then(|l| l.as_str()).map(String::from);
        }
    }

    let mut risks: Vec<String> = vec![];
    if rest.is_none() {
        risks.push("REST API disabled/blocked → fallback: crawl sitemap HTML (less metadata).".into());
    }
    let has = |p: &str| plugins.iter().any(|x| x.contains(p));
    if has("woocommerce") || types.iter().any(|t| t["slug"] == "product") {
        risks.push("WooCommerce: cart/checkout/account cannot run on a static site. Catalog pages can be migrated; selling needs another platform.".into());
    }
    for (p, n) in [("contact-form-7", "Contact Form 7"), ("wpforms", "WPForms"), ("gravityforms", "Gravity Forms"), ("ninja-forms", "Ninja Forms"), ("fluentform", "Fluent Forms"), ("elementor-pro", "Elementor Pro forms")] {
        if has(p) {
            risks.push(format!("{}: forms need a replacement endpoint (Worker / form service).", n));
        }
    }
    let search_re = Regex::new(r"(?i)search").unwrap();
    for f in dom::qsa(&doc, "form") {
        let s = format!("{}{}{}", dom::attr(&f, "role").unwrap_or_default(), dom::attr(&f, "class").unwrap_or_default(), dom::attr(&f, "action").unwrap_or_default());
        if !search_re.is_match(&s) {
            risks.push("Homepage has a non-search <form> → needs a replacement.".into());
            break;
        }
    }
    if !dom::qsa(&doc, "form[role=search], form.search-form, input[name=s]").is_empty() {
        risks.push("Site search (?s=) will not work statically → replaced by client-side search or removed.".into());
    }
    if has("wpml") || has("polylang") || has("translatepress") {
        risks.push("Multilingual plugin detected → verify language URL prefixes and hreflang.".into());
    }
    if has("elementor") {
        risks.push("Elementor: per-page CSS + frontend JS are carried over; check sliders/popups/animations visually.".into());
    }
    if has("revslider") || has("LayerSlider") {
        risks.push("Slider plugin: JS-driven, check visually.".into());
    }
    if let Some(n) = counts.get("comments").and_then(|v| v.as_i64()).filter(|n| *n > 0) {
        risks.push(format!("{} public comments: kept as static HTML; new comments disabled.", n));
    }
    if counts.get("media").and_then(|v| v.as_i64()).map(|n| n > 15000).unwrap_or(false) {
        risks.push("Very large media library: Workers static assets max ~20k files per version — may need R2 for uploads.".into());
    }

    let mut sitemap_paths: Vec<String> = sitemap_urls.into_iter().collect();
    sitemap_paths.sort();
    let mut sq: Vec<String> = sitemap_queries.into_iter().collect();
    sq.sort();
    let name = match rest_root.get("name").and_then(|n| n.as_str()) {
        Some(n) => n.to_string(),
        None => dom::qs(&doc, r#"meta[property="og:site_name"]"#)
            .and_then(|e| dom::attr(&e, "content"))
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| dom::qs(&doc, "title").map(|t| php_trim(&t.text_contents()).to_string()).unwrap_or_default()),
    };
    let seo_plugin = namespaces.iter().find(|n| Regex::new(r"(?i)yoast|rankmath|aioseo|seopress").unwrap().is_match(n)).cloned();
    let lang = dom::document_element(&doc).and_then(|e| dom::attr(&e, "lang")).filter(|l| !l.is_empty()).unwrap_or_else(|| "en".into());
    let mut survey: IndexMap<&str, Value> = IndexMap::new();
    survey.insert("input", json!(input));
    survey.insert("homeUrl", json!(home.url));
    survey.insert("origin", json!(origin));
    survey.insert("hosts", json!(hosts));
    survey.insert("surveyedAt", json!(gmdate_c(now_epoch())));
    survey.insert("name", json!(name));
    survey.insert("description", rest_root.get("description").cloned().unwrap_or(json!("")));
    survey.insert("lang", json!(lang));
    survey.insert("generator", dom::qs(&doc, "meta[name=generator]").and_then(|e| dom::attr(&e, "content")).map(Value::from).unwrap_or(Value::Null));
    survey.insert("isWordPress", json!(true));
    survey.insert("wordpressCheck", wp_check);
    survey.insert("rest", json!(rest));
    survey.insert("namespaces", json!(namespaces));
    survey.insert("seoPlugin", json!(seo_plugin));
    survey.insert("types", json!(types));
    survey.insert("counts", Value::Object(counts.clone()));
    survey.insert("frontPage", match front_page_id { Some(id) => json!({"type": "page", "id": id}), None => json!({"type": "posts"}) });
    survey.insert("samplePost", json!(sample_post));
    survey.insert("permalinkHint", json!(sample_post.as_ref().and_then(|s| parse_url(s)).and_then(|u| u.path)));
    survey.insert("theme", json!(theme));
    survey.insert("plugins", json!(plugins));
    survey.insert("sitemap", json!({"source": sitemap_files.first(), "sources": sitemap_files.iter().collect::<Vec<_>>(), "count": sitemap_paths.len()}));
    survey.insert("sitemapPaths", json!(sitemap_paths));
    survey.insert("sitemapQueries", json!(sq));
    survey.insert("risks", json!(risks));
    let v = serde_json::to_value(&survey).unwrap();
    write_json(&ws.survey, &v);
    logmsg!(
        "surveyed {}: REST {}, {}, sitemap {} URLs, theme {}",
        origin,
        if rest.is_some() { "yes" } else { "NO" },
        json_compact(&Value::Object(counts)),
        sitemap_paths.len(),
        theme.join(",")
    );
    let mut shown = v.clone();
    shown["sitemapPaths"] = json!(format!("({} paths)", sitemap_paths.len()));
    println!("{}", json_encode(&shown, &JsonOpts { pretty: true, unicode: false }));
    0
}
