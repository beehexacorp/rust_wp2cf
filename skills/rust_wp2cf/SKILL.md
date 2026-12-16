---
name: rust_wp2cf
description: Migrate a public WordPress website to a static site on Cloudflare Workers with the whole pipeline written in Rust (one `wp2cf` binary, no Astro, no PHP) - survey, export (REST API + full crawl), keep every old URL, download all media and theme assets, build with a Rust static generator, verify 100% URL coverage, visually diff against the live site, fix, deploy a noindex preview on workers.dev, then go live after the owner approves. Use when the user asks to migrate a WordPress site to Cloudflare or to a static site and wants the Rust edition, or types /rust_wp2cf <url>. For the Node/Astro version use wp2cf; for PHP use php_wp2cf.
license: MIT
compatibility: Needs a recent stable Rust toolchain (cargo; tested with Rust 1.100) to build the `wp2cf` binary, or a prebuilt binary on PATH. The visual compare uses Node + Playwright (scripts/shot.mjs) when present, else a Chrome/Chromium binary. Deploying needs Node (npx wrangler) and a Cloudflare account.
metadata:
  version: "0.1.0"
  derived-from: php_wp2cf 0.1.3 (PHP edition), itself derived from wp2cf 0.2.0 (Node/Astro)
---

# rust_wp2cf: WordPress → static site (Rust) → Cloudflare Workers

Command line: `wp2cf` (stands for WP (WordPress) to CF (Cloudflare)). Use the repo's `bin/wp2cf` (two levels above
the real path of this skill directory; it builds `target/release/wp2cf` with cargo on first use and after source
changes) or a `wp2cf` binary on PATH (`cargo install --git https://github.com/beehexacorp/rust_wp2cf`). Below,
`wp2cf` means either.

Goal: the old site served statically from Cloudflare, **looking the same and keeping every URL**, no WordPress left.
Input is only the public URL (no admin login, SSH or database dump). Everything up to a preview deploy is automatic;
going live (custom domain / DNS) always waits for the site owner's explicit OK. Only migrate sites the user owns or
is authorised to migrate.

**What is Rust and what is not.** survey, export (crawl, shell detection, assets), scaffold, build (replaces Astro),
verify, the local static server and the pixel diff are one Rust binary with a few small crates (ureq for HTTP,
kuchikiki/html5ever for HTML, png, regex, serde_json). Two things stay Node, as in the PHP edition: `wrangler` (the
Cloudflare deploy tool, run through `npx`) and the screenshot helper `scripts/shot.mjs` (Playwright). The binary also
carries a copy of `shot.mjs`, so it works without this folder. Cloudflare Workers serve the result as static HTML.

It is a line-by-line port of php_wp2cf: given the same site it writes byte-identical `content/`, `public/` and
`dist/` (see the parity tests in the repo's `tests/`).

## How it works (read once)

Each URL of the old site becomes `content/pages/<path>.html`: frontmatter (one `key: <json>` per line: title, dates,
categories, tags, author, the original SEO `<head>` tags, ids of its theme shell and CSS/JS fragments) + the page's
main content HTML.
- **Shell** = theme chrome around the content (header, sidebar, footer). For each template the export diffs 3 pages
  and takes the lowest common ancestor of the differences as the content root; shells are deduplicated in
  `content/_data/shells.json`. The page title inside the chrome is the placeholder `<!--WP2CF-TITLE-->`.
- **Fragments** = every stylesheet, `<style>` and `<script>` of the old pages, deduplicated in
  `content/_data/fragments.json`. Comment, form, captcha, emoji and stats scripts are dropped (`DROP_SCRIPT` in
  `src/export.rs`).
- **Assets** (uploads, theme/plugin CSS/JS/fonts, files referenced by CSS `url()`) are downloaded into `public/` at the
  **same paths**, so `/wp-content/uploads/...` keeps working. Files > 25 MB (Workers limit) are skipped and listed.
  An empty (0-byte) response counts as a failed download and is retried; `verify` fails on 0-byte assets.
- `build` writes `dist/`: every page (original head fragments + SEO tags + shell + body), `sitemap.xml`, `feed.xml`,
  `404.html`, and copies `public/` (assets, `_redirects`, `_headers`). `--preview` adds noindex.
- Bodies stay HTML (not Markdown) on purpose: the original theme CSS styles them, so the site looks the same with no
  manual theming. The content is plain files: edit `content/pages/*.html`, run `wp2cf build` again.
- HTML is parsed with scripting off (like PHP's parser) and `<noscript>` blocks are swapped for inert placeholders
  while parsing and restored when writing, so a `<noscript><img></noscript>` in `<head>` cannot move later
  stylesheets into `<body>`. Do not remove this when editing `src/export.rs`.

Workspace layout: `<workspace>/{content,public,dist,migration}` + `wrangler.jsonc`; `migration/` holds survey, crawl,
raw HTML, verify and compare results.

## Steps

1. **Run the pipeline.** By default a run is a **sample**: only 3 pages (homepage, one content page, one listing page)
   exported, built, compared and **deployed as a preview**. Links to pages that were not migrated point to the live
   site. Use it to show the owner the result before migrating everything:
   ```bash
   wp2cf migrate <url> [workspace]           # sample: 3 pages + preview deploy
   wp2cf migrate <url> [workspace] --full    # the whole site
   ```
   Config (optional) `~/.config/wp2cf/env` (shared with the other editions): `CLOUDFLARE_API_TOKEN`,
   `CLOUDFLARE_ACCOUNT_ID`, `WP2CF_PREVIEW_ZONE` (preview at `https://<site-slug>.<zone>`), `WP2CF_WORKSPACE`
   (default `$PWD/wp2cf-sites`), `WP2CF_NO_DEPLOY=1`, `WP2CF_NO_COMPARE=1`, `WP2CF_CHROME` (Chrome binary for the
   CLI fallback), `WP2CF_NO_PLAYWRIGHT=1`. Full runs: sites with > 5000 URLs need `--max-pages 20000`; be gentle with
   small hosts: `--concurrency 2`. After template fixes, rerun the export without crawling and rebuild:
   `wp2cf export --out <ws> --no-crawl && wp2cf build --out <ws>` (reuses `migration/raw/`; keeps sample mode if you
   pass `--sample` again).
   Read the JSON summary (it includes `preview`). The survey checks first that the site is WordPress (at least one
   strong signal: REST `wp/v2`, generator meta, `api.w.org` link; or two medium ones: `/wp-content/`, `/wp-includes/`
   on the same site, xmlrpc/pingback, WP emoji/block scripts). If not, `migrate` prints the report and **exits 3**
   with nothing migrated (`migration/survey.json` → `wordpressCheck`): give the user that report and stop. Also stop
   if the homepage fails. For a sample run, do steps 3 and 6 (visual check, short report with the preview URL) and
   stop; steps 2, 4, 5, 7 are for `--full`.
2. **Coverage must be 100%.** `migration/verify.json` → `missingOld` = old URLs that would 404 or show the wrong
   content (old `?query` URLs count too). `crawlTruncated` > 0 = the crawl hit `--max-pages`: rerun higher.
   `queryLinks` = links like `?query-9-page=2` / `?paged=2` that a static host would answer with the base page.
   Content query strings (`query-N-page`, `paged`, `page_id`, `p`, `cat`, …) are crawled and exported as static pages
   (`/blogs/?query-9-page=2` → `/blogs/query-9-page/2/`, links rewritten, the old URL redirects via a small script on
   the base page). Usual remaining causes: pages reachable only via JS (load-more / infinite scroll via admin-ajax) or
   forms. Fix (enqueue them, or add a redirect), rebuild, rerun `wp2cf verify --out <ws>`.
   For each `brokenInternal` target, check the old site (`curl -sI <origin><path>`): links that were already broken
   there are fine — list them in the report. `emptyFiles` must be empty.
   **100% is not proof the crawl was complete** — it only covers URLs the crawler found. On every new site, check
   against the live WordPress before calling a full run done: REST counts (`survey.json` → `counts`) vs exported kinds
   (`export.json` → `kinds`); every listing (blog, category, archive) reaches its last page and lists every post; all
   sitemaps (`survey.json` → `sitemap.sources`). Put the result in the report.
3. **Visual check — look at the images yourself.** `migration/compare/report.json` (worst first) and the PNGs
   (old | new | red diff). Target: average < 2% and no page > 10%, desktop and mobile. Screenshots come from
   Playwright (scrolls, so lazy images load: trustworthy) or, without it, the Chrome CLI (cannot scroll: a rough
   guide, expect false diffs on lazy-loaded pages). Typical fixes:
   - missing JS behaviour (menu toggle, slider, embeds) → a script was dropped by `DROP_SCRIPT`; relax it, re-export
     with `--no-crawl`;
   - layout differences on one template only → that template's shell (see `sample` in `shells.json`);
   - a broken image or a few pixels of offset → a 0-byte or missing asset (`migration/assets.json`, `emptyFiles`);
   - missing fonts/icons → asset not downloaded or a blocked external CDN.
   Rebuild, serve `dist/` with `wp2cf serve <ws>/dist --port <port>` (it ignores `_redirects`, fine for comparing)
   and rerun `wp2cf compare --out <ws> --target http://127.0.0.1:<port>`. Ignore cookie banners, rotating widgets,
   live counters.
4. **Things a static site cannot do** — handle each one, never drop silently:
   - forms (`pagesWithForms`, elements marked `data-wp2cf-form`): propose a replacement (a Worker endpoint that
     emails/forwards submissions, or a form service); site search (`?s=`) → client-side search or remove; comments →
     existing ones stay as static HTML, new comments are off;
   - WooCommerce cart/checkout, memberships, logins → cannot be migrated; tell the user before going further;
   - files > 25 MB (`assetsLeftOnOrigin`) → an R2 bucket + redirect, or another host;
   - `?p=123` / `?page_id=` shortlinks are not covered by `_redirects` (path-only matching).
   Ask the user only for real choices (e.g. where form submissions should go); decide the rest.
5. **Preview deploy** (safe: noindex; `migrate` already does it unless `WP2CF_NO_DEPLOY=1`):
   ```bash
   wp2cf deploy <workspace> preview
   ```
   → `https://<site-slug>.<WP2CF_PREVIEW_ZONE>` if set (wrangler refuses if that hostname already has a DNS record —
   never delete records to make room), plus `https://<name>-preview.<account-subdomain>.workers.dev`. Auth:
   `CLOUDFLARE_API_TOKEN` (Workers Scripts Edit; plus `CLOUDFLARE_ACCOUNT_ID` if the token sees several accounts) or
   `npx wrangler login`. Rerun `wp2cf compare` against the preview URL once.
6. **Report** — write `migration/report.md` in the user's language: pages migrated by kind, coverage, visual diff
   numbers and worst pages, what cannot work statically and what was done about it, links already broken on the old
   site, the preview URL, the go-live checklist below. Show the user the preview URL and a short summary
   (`wp2cf summary <workspace>`).
7. **Go live — only after the owner explicitly says so** (it changes the live site):
   - the domain's zone must be in the Cloudflare account; add `{ "pattern": "<domain>", "custom_domain": true }`
     (and `www.<domain>`) to `routes` in `wrangler.jsonc`, then `wp2cf deploy <ws> production`;
   - before: lower the DNS TTL; keep the old hosting running ≥ 7 days for rollback;
   - after: `curl -sI` a sample of old URLs, submit `/sitemap.xml` in Google Search Console, re-test forms.

## Limits

- Pages are found through links, sitemaps and the REST API; orphan pages with none of these are missed.
- Listing pages (blog home, category, tag, author, pagination) are snapshots. New posts added later need a listing
  generator (posts are in `content/pages/*` with `kind: "post"` and dates).
- Subdirectory installs (example.com/blog/) export fine, but serving under a sub-path needs a Worker route like
  `example.com/blog/*` instead of a custom domain.
- If the REST API is blocked, only the crawl is used (less metadata: no dates/categories in frontmatter).
- HTML is read as UTF-8 (invalid bytes are replaced); sites served in another charset are not converted.
- Verified on the local parity fixture (byte-identical to php_wp2cf) and on wordpressfoundation.org (sample and full
  run, see the repo README). Other themes and page builders may need fixes: check query-string pagination and forms
  by hand on a new kind of site.
