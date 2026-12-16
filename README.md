# wp2cf (Rust edition)

**wp2cf** = **WP** (WordPress) to **CF** (Cloudflare). It migrates a public WordPress site to a **static site on Cloudflare Workers**. This edition has the whole pipeline in **one Rust binary**, with no Astro, no PHP and no Node framework.

Give it a URL. It keeps **every old URL**, downloads all media and theme assets, rebuilds each page as plain HTML that the original theme CSS still styles, checks URL coverage, compares the result with the live site pixel by pixel, and deploys a **noindex preview**. Going live is always a separate, deliberate step.

It is also an [Agent Skill](skills/rust_wp2cf/SKILL.md) for Claude Code and other agents, so an AI agent can run and supervise a migration.

> **Status: early (0.1.0).** A line-by-line port of the PHP edition ([php_wp2cf](https://github.com/beehexacorp/php_wp2cf)). On the parity tests it writes byte-identical `content/`, `public/` and `dist/` to the PHP edition. Verified end to end on wordpressfoundation.org (see [Results](#results)). Other themes and page builders may need fixes. Issues and pull requests are welcome.

## Names

| What | Name |
| :-- | :-- |
| Command line | `wp2cf` |
| Cargo package | `wp2cf` (binary `wp2cf`) |
| Agent skill | `rust_wp2cf` (type `/rust_wp2cf <url>`) |
| Repository | `beehexacorp/rust_wp2cf` |

The skill is called `rust_wp2cf` so it does not clash with the Node/Astro skill `wp2cf` or the other editions. All editions read the same config file and environment variables (`~/.config/wp2cf/env`, `WP2CF_*`).

## Why

- WordPress hosting is a recurring cost and a security chore for sites that rarely change.
- A static site on Cloudflare is fast and cheap, and has no PHP or database to patch.
- Rebuilding a theme by hand is slow and changes the look. wp2cf keeps the original HTML and CSS.
- The Rust edition is a single self-contained binary: no interpreter to install on the machine that runs the migration.

## What is Rust and what is not

survey, export (REST API, full crawl, theme shell detection, assets), scaffold, build (the static generator that replaces Astro), verify, the local static server and the pixel diff are Rust. Dependencies are kept small: `ureq` (HTTP with rustls, gzip/brotli), `kuchikiki` + `html5ever` (HTML parsing and CSS selectors), `png`, `regex`, `serde_json`/`indexmap`, `sha1_smol` and `unicode-normalization`. HTML is written by the binary's own serializer, which follows the PHP edition's output exactly.

Two things stay Node, as in the PHP edition:

- `wrangler`, the Cloudflare deploy tool (run through `npx`);
- `skills/rust_wp2cf/scripts/shot.mjs`, the Playwright screenshot helper (the binary embeds a copy, so it also works when installed with `cargo install`). Without Playwright the compare falls back to a Chrome/Chromium binary, which cannot scroll, so expect false diffs on lazy-loaded pages.

## Requirements

- A recent stable Rust toolchain to build (`cargo`; tested with Rust 1.100 on Linux)
- Node with `npx`, for `wrangler` and, optionally, Playwright for screenshots
- `bash` (only to read the optional `~/.config/wp2cf/env` file)
- A Cloudflare account, only to deploy

## Install

```bash
# Cargo
cargo install --git https://github.com/beehexacorp/rust_wp2cf
wp2cf help

# From source (bin/wp2cf builds target/release/wp2cf on first use and after changes)
git clone https://github.com/beehexacorp/rust_wp2cf.git
rust_wp2cf/bin/wp2cf help

# As a Claude Code skill
ln -s "$PWD/rust_wp2cf/skills/rust_wp2cf" ~/.claude/skills/rust_wp2cf
```

The agent instructions are in [`skills/rust_wp2cf/SKILL.md`](skills/rust_wp2cf/SKILL.md).

## Quick start

```bash
wp2cf migrate https://example.com ./example          # sample: 3 pages, preview deploy
wp2cf migrate https://example.com ./example --full   # the whole site
WP2CF_NO_DEPLOY=1 wp2cf migrate https://example.com  # everything except the deploy
```

A run is a **sample of 3 pages** by default, so you can look at the result before migrating everything.

## Commands

The same commands as the PHP edition, plus `serve` (it replaces `php -S` for the local compare).

| Command | Result |
| :-- | :-- |
| `wp2cf migrate <url> [workspace] [--full]` | the whole pipeline below |
| `wp2cf survey <url> --out <ws>` | WordPress check (exit 3 and a report if the site is not WordPress), REST availability, counts, theme, plugins, sitemaps, risks |
| `wp2cf export --out <ws> [--sample] [--no-crawl]` | REST API + full crawl, assets downloaded to the same paths |
| `wp2cf scaffold --out <ws>` | `wrangler.jsonc`, `_redirects`, `_headers` |
| `wp2cf build --out <ws> [--preview]` | `dist/` with pages, `sitemap.xml`, `feed.xml`, `404.html` |
| `wp2cf verify --out <ws> [--strict-links]` | URL coverage, broken links, empty files, 25 MB limit |
| `wp2cf compare --out <ws> --target <url>` | old / new / diff PNGs and a ranked report |
| `wp2cf serve <dir> [--port N]` | serve a `dist/` folder on 127.0.0.1 |
| `wp2cf deploy <ws> preview\|production` | scaffold, build, verify, then deploy with wrangler |
| `wp2cf summary <ws>` | JSON summary of a run |

Export options: `--max-pages N` (default 5000), `--concurrency N` (default 6; use 2 for small hosts).

## Configuration

Optional file `~/.config/wp2cf/env` (or set the variables in your shell):

| Variable | Meaning |
| :-- | :-- |
| `CLOUDFLARE_API_TOKEN`, `CLOUDFLARE_ACCOUNT_ID` | deploy credentials (or run `npx wrangler login`) |
| `WP2CF_PREVIEW_ZONE` | preview at `https://<site-slug>.<zone>` |
| `WP2CF_WORKSPACE` | workspace folder (default `$PWD/wp2cf-sites`) |
| `WP2CF_NO_DEPLOY=1`, `WP2CF_NO_COMPARE=1` | skip the deploy or the visual compare |
| `WP2CF_NO_PLAYWRIGHT=1`, `WP2CF_CHROME` | force the Chrome fallback, or pick the binary |
| `WP2CF_CONFIG` | another config file (`/dev/null` for none) |

HTTP requests honour `http_proxy`, `https_proxy` and `ALL_PROXY`.

## How it works

Everything stays in the workspace as plain files:

- `content/`: one HTML file per URL with JSON frontmatter. Edit `content/pages/*.html`, then run `wp2cf build` again.
- `public/`: downloaded assets at their original paths, so `/wp-content/uploads/...` still resolves.
- `dist/`: the build the Worker serves.
- `migration/`: survey, crawl, verify and compare results.

Design choices (shared with the other editions):

- **HTML, not Markdown.** The original theme CSS still applies, so the site looks the same without theming.
- **Shells** (header, sidebar, footer) are found by diffing pages of one template and stored once.
- **Fragments** (stylesheets, inline styles, scripts) are deduplicated. Comment, form, captcha and stats scripts are dropped.
- **Large files** over 25 MB (the Workers limit) stay on the origin and are listed.
- **Query-string pagination** (`?paged=2`, `?query-9-page=2`) is crawled and exported as static pages.

Source layout: `src/survey.rs`, `export.rs`, `scaffold.rs`, `build.rs`, `verify.rs`, `compare.rs` (one per step), `assets.rs`, `http.rs`, `dom.rs` (parser and serializer), `serve.rs`, `util.rs`, `main.rs` (CLI, `migrate`, `deploy`, `summary`).

## Results

| Test | Result |
| :-- | :-- |
| Local fixture, `tests/pipeline-parity.sh` (Vietnamese URLs, entities, inline SVG, `<template>`, `<noscript>`, srcset, forms, query pagination) | full run: 12 content, 10 public, 21 dist files byte-identical to php_wp2cf; sample run: 7, 9 and 15 files identical; sample coverage 100%, visual diff 0.00% |
| `tests/full-smoke.sh` | query aliases, recursive CSS assets, non-WordPress rejection (exit 3): pass |
| `tests/export-parity.sh` on a saved wordpressfoundation.org sample | 7 content, 117 public, 123 dist files identical to php_wp2cf |
| wordpressfoundation.org, sample (3 pages) | coverage 100%, visual diff 0% on all 6 screenshots (desktop + mobile) |
| wordpressfoundation.org, full run (`--concurrency 2`, about 7 minutes) | 216 pages (66 posts, 32 pages, 53 tags, 23 authors, 22 categories …), 231 assets, 100% coverage (216/216), 0 query links, 0 empty files; average visual diff 0.17% on 24 screenshots, worst 3.08% (an attachment page whose Jetpack comment form is removed on purpose); the one broken internal link also 404s on the old site |
| `cargo test` | 11 unit tests (URL resolution, relativize, query paths, PHP-compatible JSON, hash, MT19937 sampling, serializer, JSONC) |

The parity tests need a sibling checkout of [php_wp2cf](https://github.com/beehexacorp/php_wp2cf) (or `PHP_WP2CF_REPO=/path`), PHP 8.4+ and Python 3. They use `WP2CF_CONFIG=/dev/null` and `WP2CF_NO_DEPLOY=1`, and the fixture tests never contact a public site.

## Limits

A static site cannot do everything WordPress did. The tool flags these instead of hiding them:

- Forms, site search and new comments need a replacement (a Worker endpoint, a form service, client-side search).
- WooCommerce cart and checkout, memberships and logins cannot be migrated.
- Listing pages (blog, category, tag, pagination) are snapshots.
- Pages reachable only through JavaScript (infinite scroll, `admin-ajax`), or with no link, sitemap entry or REST record, are missed.
- Without the REST API only the crawl is used, so dates and categories are missing.

100% URL coverage only covers URLs the crawler found. Compare REST counts, listings and sitemaps with the live site before calling a full run done.

## Known issues

- Pages are read as UTF-8; a site served in another charset is not converted (invalid bytes are replaced).
- Tested on Linux only. The local server and the compare are simple and single-host; no Windows test yet.
- `wp2cf deploy <ws> preview` was tested up to `wrangler deploy --dry-run` (scaffold, noindex build, verify, asset upload plan); no real Cloudflare deploy was made for this release.
- Visual compare on wordpressfoundation.org only; page builders (Elementor, Bricks, Divi) are untested in this edition.

## Responsible use

Only migrate sites you own or are authorised to migrate. Be gentle with small hosts (`--concurrency 2`).

## Contributing

Issues and pull requests are welcome. Say which site type you tested on (theme, page builder, plugins) and attach the relevant part of `migration/verify.json` or `migration/compare/report.json`. Do not include private site data. Run `cargo test` and `tests/pipeline-parity.sh` before sending a change to `src/export.rs`, `build.rs` or `dom.rs`.

## Credits and licence

Built by [Beehexa](https://www.beehexa.com/). Other editions: [wp2cf](https://github.com/beehexacorp/wp2cf) (Node/Astro), [php_wp2cf](https://github.com/beehexacorp/php_wp2cf), [python_wp2cf](https://github.com/beehexacorp/python_wp2cf), [ruby_wp2cf](https://github.com/beehexacorp/ruby_wp2cf), [java_wp2cf](https://github.com/beehexacorp/java_wp2cf), [csharp_wp2cf](https://github.com/beehexacorp/csharp_wp2cf). Questions: hello@beehexa.com.

[MIT](LICENSE)
