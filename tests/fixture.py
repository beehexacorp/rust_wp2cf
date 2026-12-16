"""Loopback-only WordPress-shaped site, for reproducible comparison."""
import argparse
import json
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

p = argparse.ArgumentParser()
p.add_argument("port", type=int)
p.add_argument("--non-wordpress", action="store_true")
p.add_argument("--pagination", action="store_true")
p.add_argument("--rich", action="store_true", help="extra pages that stress HTML parsing, Unicode URLs and assets")
options = p.parse_args()

pages = {
    "/": ("Fixture home", "home page", "Welcome to the sample site."),
    "/notes/": ("Notes & examples", "single single-post postid-17", "A short fixture post."),
    "/second/": ("Second note", "single single-post postid-18", "A second post for shell detection."),
    "/category/news/": ("News", "archive category category-id-3", "The sample archive."),
    "/category/updates/": ("Updates", "archive category category-id-4", "Another sample archive."),
}

RICH_BODY = """<div class="entry-content"><p>Tiếng Việt có dấu &amp; ký tự đặc biệt: “quotes” — dash&nbsp;nbsp &#8217; &lt;tag&gt;</p>
<p>Unclosed paragraph<p>Second <b>bold <i>nested</b> mis-nested</i></p>
<img src="images/logo.svg" alt="relative" srcset="/wp-content/uploads/dot.svg 1x, /wp-content/uploads/dot-2x.svg 2x" data-x="a<b>c">
<noscript><img src="/wp-content/uploads/noscript.svg" alt="ns"></noscript>
<template id="tpl"><span class="in-template">hidden</span></template>
<svg width="10" height="10" viewBox="0 0 10 10"><use xlink:href="#icon"></use><circle cx="5" cy="5" r="4"/></svg>
<table><tr><td>cell</td></tr></table>
<form action="/wp-admin/admin-ajax.php" method="post"><input name="q" value="x &quot;y&quot;"></form>
<a href="/category/news/?query-9-page=2&amp;utm_source=x">Older</a> <a href="https://www.example.invalid/x">ext</a>
<style>.entry-content{color:#123}</style>
<script type="application/ld+json">{"@type":"Article","name":"A \\u2028 b"}</script>
<script>var cfg = {"url":"\\/wp-content\\/uploads\\/data.json","t":"<\\/div>"};</script>
<!-- a comment --></div>"""

if options.rich:
    pages["/b%C3%A0i-vi%E1%BA%BFt/"] = ("Bài viết tiếng Việt – “thử”", "single single-post postid-19", "Nội dung có dấu.")

class Site(BaseHTTPRequestHandler):
    def do_GET(self):
        uri = urlsplit(self.path)
        query = parse_qs(uri.query)
        origin = f"http://127.0.0.1:{options.port}"
        headers = {}
        code = 200
        mime = "text/html; charset=utf-8"
        path = uri.path
        if options.non_wordpress:
            body = "<!doctype html><title>Static fixture</title>" if path == "/" else ""
            code = 200 if path == "/" else 404
        elif path.startswith("/wp-json"):
            mime = "application/json"
            route = path.removeprefix("/wp-json").strip("/")
            if not route:
                value = {"namespaces": ["wp/v2"], "name": "Fixture WP", "description": "Local test site"}
            elif route == "wp/v2/types":
                value = {"post": {"slug": "post", "rest_base": "posts", "name": "Posts"}}
            elif route == "wp/v2/posts":
                value = [
                    {"id": 17, "type": "post", "link": origin + "/notes/", "title": {"rendered": "Notes &amp; examples"}, "date_gmt": "2026-06-01T13:10:00", "modified_gmt": "2026-06-02T13:10:00", "excerpt": {"rendered": "<p>Test note</p>"}, "categories": [3]},
                    {"id": 18, "type": "post", "link": origin + "/second/", "title": {"rendered": "Second note"}, "date_gmt": "2026-05-01T13:10:00"},
                ]
            elif route == "wp/v2/categories":
                value = [{"id": 3, "name": "News", "slug": "news", "count": 2, "link": origin + "/category/news/"},
                         {"id": 4, "name": "Updates", "slug": "updates", "count": 1, "link": origin + "/category/updates/"}]
            else:
                value = []
            if isinstance(value, list):
                headers = {"X-WP-Total": str(len(value)), "X-WP-TotalPages": "1"}
                value = value[:int(query.get("per_page", ["100"])[0])]
            body = json.dumps(value)
        elif path == "/robots.txt":
            mime, body = "text/plain", f"Sitemap: {origin}/wp-sitemap.xml\n"
        elif path == "/wp-sitemap.xml":
            mime = "application/xml"
            body = "<urlset>" + "".join(f"<url><loc>{origin}{page}</loc></url>" for page in pages) + "</urlset>"
        elif path == "/wp-content/themes/example/style.css":
            mime, body = "text/css", '@import "palette.css"; main { padding: 20px; border: 1px solid #987; background-image: url(../../uploads/dot.svg); background-repeat: no-repeat; background-position: right bottom; }'
        elif path == "/wp-content/themes/example/palette.css":
            mime, body = "text/css", "body { font: 18px system-ui; background: #f9f8f7; color: #231; margin: 20px; }"
        elif path == "/wp-content/uploads/dot.svg":
            mime, body = "image/svg+xml", '<svg xmlns="http://www.w3.org/2000/svg" width="20" height="20"><circle cx="10" cy="10" r="8" fill="teal"/></svg>'
        elif options.rich and path in ("/wp-content/uploads/dot-2x.svg", "/wp-content/uploads/noscript.svg", "/b%C3%A0i-vi%E1%BA%BFt/images/logo.svg", "/notes/images/logo.svg", "/wp-content/uploads/data.json"):
            mime = "application/json" if path.endswith(".json") else "image/svg+xml"
            body = '{"ok":true}' if path.endswith(".json") else '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="orange"/></svg>'
        elif path in pages:
            title, style, copy = pages[path]
            if query.get("paged") == ["2"]:
                copy = "Page two of the archive."
            paging = '<a href="?paged=2">Next page</a>' if (path == "/category/news/" or (options.rich and path == "/b%C3%A0i-vi%E1%BA%BFt/")) and "paged" not in query and options.pagination else ""
            body = f'''<!doctype html><html lang="en"><head><title>{title}</title>
<meta name="generator" content="WordPress 6.9">
<link rel="https://api.w.org/" href="{origin}/wp-json/">
<link rel="stylesheet" href="/wp-content/themes/example/style.css"></head>
<body class="{style}"><header><nav><ul><li class="menu-item"><a href="/">Home</a></li>
<li class="menu-item"><a href="/notes/">Notes</a></li><li class="menu-item"><a href="/category/news/">News</a></li></ul></nav></header>
<main><h1>{title}</h1><p>{copy}</p>{RICH_BODY if options.rich and path in ("/b%C3%A0i-vi%E1%BA%BFt/", "/notes/") else ""}<img src="/wp-content/uploads/dot.svg" alt="Dot">{paging}</main><footer>Local fixture</footer>
<script>document.documentElement.dataset.ready="true";</script></body></html>'''
        else:
            code, body = 404, "<title>Missing</title>"
        self.send_response(code)
        self.send_header("Content-Type", mime)
        for key, val in headers.items():
            self.send_header(key, val)
        self.end_headers()
        self.wfile.write(body.encode())

ThreadingHTTPServer(("127.0.0.1", options.port), Site).serve_forever()
