# Changelog

## 0.1.0

- First release of the Rust edition: survey (with the WordPress check, exit 3 for other platforms), export (REST +
  full crawl, shell detection, query-string pagination, assets at the same paths), scaffold, build (static generator,
  no Astro), verify (URL coverage, broken links, Workers limits), visual compare (Playwright or Chrome CLI, PNG pixel
  diff), local static server, preview/production deploy through wrangler, and `migrate` for the whole pipeline.
- Port of php_wp2cf 0.1.3 plus its unreleased fixes (WordPress check, compare `report.json` when skipped); writes
  byte-identical `content/`, `public/` and `dist/` on the parity tests.
- `serve` command replaces `php -S` for the local compare; the binary embeds `shot.mjs`.
- HTTP honours `http_proxy` / `https_proxy` / `ALL_PROXY` (like curl in the PHP edition).
