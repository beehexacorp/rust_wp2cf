// wp2cf (Rust edition): migrate a public WordPress site to a static site on Cloudflare Workers.
// One binary with the same commands as php_wp2cf. Only wrangler (deploy) and Playwright (screenshots) stay Node.
mod assets;
mod build;
mod compare;
mod dom;
mod export;
mod http;
mod scaffold;
mod serve;
mod survey;
mod util;

use serde_json::{json, Value};
use std::process::{Command, Stdio};
use util::*;

const HELP: &str = "wp2cf: migrate a public WordPress site to a static site on Cloudflare Workers (Rust edition)

Usage: wp2cf <command> [args]
  migrate <url> [workspace] [--full]   whole pipeline (sample of 3 pages unless --full)
  survey <url> --out <ws>              WordPress check + inspect the site (exit 3: not WordPress)
  export --out <ws>                    REST + crawl, download assets
  scaffold --out <ws>                  wrangler.jsonc, _redirects, _headers
  build --out <ws> [--preview]         write dist/
  verify --out <ws>                    URL coverage, broken links
  compare --out <ws> --target <url>    visual diff old vs new
  serve <dir> [--port N]               serve a dist/ folder locally (for compare)
  deploy <ws> preview|production       deploy with wrangler
  summary <ws>                         JSON summary of a run
  version                              print the version
";

/// Same config file as the other editions: ~/.config/wp2cf/env (or WP2CF_CONFIG), sourced with bash.
fn load_config() {
    let conf = std::env::var("WP2CF_CONFIG").unwrap_or_else(|_| format!("{}/.config/wp2cf/env", std::env::var("HOME").unwrap_or_default()));
    if !std::path::Path::new(&conf).is_file() {
        return;
    }
    let Ok(o) = Command::new("bash").args(["-c", "set -a; . \"$1\" >/dev/null 2>&1; env -0", "_", &conf]).stderr(Stdio::null()).output() else { return };
    for kv in String::from_utf8_lossy(&o.stdout).split('\0') {
        if let Some((k, v)) = kv.split_once('=') {
            if (k.starts_with("WP2CF_") || k.starts_with("CLOUDFLARE_") || k == "PUBLIC_PREVIEW") && std::env::var(k).ok().as_deref() != Some(v) {
                std::env::set_var(k, v);
            }
        }
    }
}

fn me() -> String {
    std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "wp2cf".into())
}
/// Run a step of this binary; stdout to a file (or null/inherit), returns the exit code.
fn step(args: &[&str], stdout: Stdio, stderr: Stdio) -> i32 {
    Command::new(me()).args(args).stdout(stdout).stderr(stderr).status().map(|s| s.code().unwrap_or(1)).unwrap_or(1)
}
fn to_file(p: &str) -> Stdio {
    std::fs::File::create(p).map(Stdio::from).unwrap_or_else(|_| Stdio::null())
}

fn migrate(argv: &[String]) -> i32 {
    let Some(url) = argv.first() else { fail("usage: wp2cf migrate <wordpress-url> [workspace] [--full]", 2) };
    let full_url = if url.starts_with("http") { url.clone() } else { format!("https://{}", url) };
    let host = parse_url(&full_url).map(|u| u.host).unwrap_or_else(|| fail("bad URL", 2));
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let mut rest = &argv[1..];
    let base = std::env::var("WP2CF_WORKSPACE").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| format!("{}/wp2cf-sites", std::env::current_dir().unwrap().display()));
    let mut ws = format!("{}/{}", base, host);
    if let Some(first) = rest.first() {
        if !first.starts_with("--") {
            ws = first.clone();
            rest = &rest[1..];
        }
    }
    let mut sample = true;
    let mut export_args: Vec<String> = vec![];
    for x in rest {
        if x == "--full" {
            sample = false;
        } else {
            export_args.push(x.clone());
        }
    }
    let _ = std::fs::create_dir_all(&ws);
    let ws = realpath_or(&ws);
    let mig = format!("{}/migration", ws);
    let _ = std::fs::create_dir_all(&mig);

    // survey first: it checks that the site is WordPress; exit 3 = not WordPress (report already printed), stop here
    let rc = step(&["survey", url, "--out", &ws], Stdio::null(), Stdio::inherit());
    if rc == 3 {
        return 3;
    } else if rc != 0 {
        eprintln!("[wp2cf] survey failed (exit {})", rc);
        return rc;
    }
    let mut ea: Vec<&str> = vec!["export", "--out", &ws];
    if sample {
        ea.push("--sample");
    }
    ea.extend(export_args.iter().map(|s| s.as_str()));
    let rc = step(&ea, Stdio::inherit(), Stdio::inherit());
    if rc != 0 {
        return rc;
    }
    let rc = step(&["scaffold", "--out", &ws], to_file(&format!("{}/scaffold.json", mig)), Stdio::inherit());
    if rc != 0 {
        return rc;
    }
    eprintln!("{}", std::fs::read_to_string(format!("{}/scaffold.json", mig)).unwrap_or_default().trim_end());
    let log = format!("{}/build.log", mig);
    let lf = std::fs::File::create(&log).ok();
    let rc = match lf {
        Some(f) => step(&["build", "--out", &ws], Stdio::from(f.try_clone().unwrap()), Stdio::from(f)),
        None => step(&["build", "--out", &ws], Stdio::null(), Stdio::null()),
    };
    if rc != 0 {
        let l = std::fs::read_to_string(&log).unwrap_or_default();
        let lines: Vec<&str> = l.lines().collect();
        eprintln!("{}", lines[lines.len().saturating_sub(30)..].join("\n"));
        return 1;
    }
    if step(&["verify", "--out", &ws], Stdio::null(), Stdio::inherit()) != 0 {
        eprintln!("[wp2cf] verify reported problems (migration/verify.json)");
    }

    if std::env::var("WP2CF_NO_COMPARE").ok().as_deref() != Some("1") {
        match serve::start(&format!("{}/dist", ws), 0) {
            Ok(port) => {
                let target = format!("http://127.0.0.1:{}", port);
                if step(&["compare", "--out", &ws, "--target", &target, "--n", "12"], Stdio::null(), Stdio::inherit()) != 0 {
                    eprintln!("[wp2cf] compare failed or skipped (see output above)");
                }
            }
            Err(e) => eprintln!("[wp2cf] cannot start the local server for compare: {}", e),
        }
    }

    let mut preview = String::new();
    if std::env::var("WP2CF_NO_DEPLOY").ok().as_deref() != Some("1") {
        let has_token = std::env::var("CLOUDFLARE_API_TOKEN").map(|t| !t.is_empty()).unwrap_or(false);
        let logged_in = || {
            Command::new("npx").args(["--yes", "wrangler@4", "whoami"]).stderr(Stdio::null()).output().map(|o| String::from_utf8_lossy(&o.stdout).contains("associated with")).unwrap_or(false)
        };
        if has_token || logged_in() {
            let dlog = format!("{}/deploy.log", mig);
            let f = std::fs::File::create(&dlog).ok();
            let ok = match f {
                Some(f) => step(&["deploy", &ws, "preview"], Stdio::from(f.try_clone().unwrap()), Stdio::from(f)) == 0,
                None => false,
            };
            let l = std::fs::read_to_string(&dlog).unwrap_or_default();
            if ok {
                let s = read_json(&format!("{}/scaffold.json", mig)).unwrap_or(json!({}));
                preview = s.get("previewUrl").and_then(|v| v.as_str()).map(String::from).unwrap_or_else(|| {
                    regex::Regex::new(r"https://[^\s]+workers\.dev").unwrap().find(&l).map(|m| m.as_str().to_string()).unwrap_or_default()
                });
            } else {
                eprintln!("[wp2cf] preview deploy failed:");
                let lines: Vec<&str> = l.lines().collect();
                eprintln!("{}", lines[lines.len().saturating_sub(20)..].join("\n"));
            }
        } else {
            eprintln!("[wp2cf] no Cloudflare credentials — skipped deploy (npx wrangler login, or CLOUDFLARE_API_TOKEN)");
        }
    }
    summary(&ws, &preview)
}

fn deploy(argv: &[String]) -> i32 {
    let (Some(ws), Some(target)) = (argv.first(), argv.get(1)) else { fail("usage: wp2cf deploy <workspace> preview|production [wrangler args]", 2) };
    if target != "preview" && target != "production" {
        fail(&format!("target must be preview or production (got: {})", target), 2);
    }
    let ws = realpath_or(ws);
    let _ = std::fs::create_dir_all(format!("{}/migration", ws));
    // refresh wrangler.jsonc (preview domain from config), build, verify
    if step(&["scaffold", "--out", &ws], to_file(&format!("{}/migration/scaffold.json", ws)), Stdio::inherit()) != 0 {
        return 1;
    }
    let mut b = vec!["build", "--out", &ws];
    if target == "preview" {
        b.push("--preview");
    }
    if step(&b, Stdio::null(), Stdio::inherit()) != 0 {
        return 1;
    }
    let mut v = vec!["verify", "--out", &ws];
    if target == "production" {
        v.push("--strict-links"); // broken internal links block production only
    }
    if step(&v, Stdio::null(), Stdio::inherit()) != 0 {
        println!("verify failed — fix before deploying (see migration/verify.json)");
        return 1;
    }
    let node_opts = format!("{} --dns-result-order=ipv4first", std::env::var("NODE_OPTIONS").unwrap_or_default());
    let mut cmd = Command::new("npx");
    cmd.args(["--yes", "wrangler@4", "deploy"]);
    cmd.arg(if target == "preview" { "--env=preview" } else { "--env=" });
    cmd.args(&argv[2..]).current_dir(&ws).env("NODE_OPTIONS", node_opts.trim());
    cmd.status().map(|s| s.code().unwrap_or(1)).unwrap_or_else(|e| {
        eprintln!("cannot run npx wrangler: {} (install Node.js)", e);
        1
    })
}

fn summary(ws: &str, preview: &str) -> i32 {
    let ws = realpath_or(ws);
    let r = |f: &str| read_json(&format!("{}/migration/{}", ws, f)).unwrap_or(json!({}));
    let (s, e, v) = (r("survey.json"), r("export.json"), r("verify.json"));
    let c = read_json(&format!("{}/migration/compare/report.json", ws)).and_then(|x| x.as_array().cloned()).unwrap_or_default();
    let d: Vec<&Value> = c.iter().filter(|x| x.get("diffPct").is_some()).collect();
    let visual = if !d.is_empty() {
        let avg = d.iter().filter_map(|x| x["diffPct"].as_f64()).sum::<f64>() / d.len() as f64;
        json!({"avgDiffPct": round2(avg), "worst": d.iter().take(5).map(|x| format!("{} {} {}%", vstr(x.get("viewport")), vstr(x.get("path")), x["diffPct"])).collect::<Vec<_>>()})
    } else if c.first().map(|x| truthy(x.get("skipped"))).unwrap_or(false) {
        json!(format!("skipped: {}", vstr(c[0].get("reason"))))
    } else if !c.is_empty() {
        json!("no screenshots succeeded (see migration/compare/report.json)")
    } else {
        json!("skipped")
    };
    let out = json!({
        "workspace": ws, "mode": if truthy(e.get("sample")) { "sample (3 pages)" } else { "full" }, "preview": if preview.is_empty() { Value::Null } else { json!(preview) },
        "origin": s.get("origin"), "risks": s.get("risks"), "export": e, "coverage": v.get("coverage"),
        "missingOld": v.get("missingOld").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0), "brokenInternal": v.get("brokenInternal"),
        "assetsLeftOnOrigin": v.get("assetsLeftOnOrigin").and_then(|m| m.as_array()).map(|a| a.len()).unwrap_or(0), "pagesWithForms": v.get("pagesWithForms"),
        "visual": visual,
    });
    println!("{}", json_pretty(&out));
    0
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let cmd = argv.first().cloned().unwrap_or_else(|| "help".into());
    let rest: Vec<String> = argv.iter().skip(1).cloned().collect();
    load_config();
    let a = Args::parse(&rest);
    let code = match cmd.as_str() {
        "survey" => survey::run(&a),
        "export" => export::run(&a),
        "scaffold" => scaffold::run(&a),
        "build" => build::run(&a),
        "verify" => verify::run(&a),
        "compare" => compare::run(&a),
        "summary" => summary(rest.first().map(|s| s.as_str()).unwrap_or("."), rest.get(1).map(|s| s.as_str()).unwrap_or("")),
        "migrate" => migrate(&rest),
        "deploy" => deploy(&rest),
        "serve" => {
            let dir = a.pos.first().cloned().unwrap_or_else(|| ".".into());
            let port: u16 = a.get("port").and_then(|p| p.parse().ok()).unwrap_or(8800);
            match serve::start(&dir, port) {
                Ok(p) => {
                    eprintln!("[wp2cf] serving {} on http://127.0.0.1:{} (Ctrl+C to stop)", dir, p);
                    loop {
                        std::thread::park();
                    }
                }
                Err(e) => fail(&format!("cannot listen: {}", e), 1),
            }
        }
        "version" | "--version" | "-V" => {
            println!("wp2cf {} (rust_wp2cf)", env!("CARGO_PKG_VERSION"));
            0
        }
        _ => {
            eprint!("{}", HELP);
            if cmd == "help" || cmd == "--help" || cmd == "-h" { 0 } else { 2 }
        }
    };
    std::process::exit(code);
}

mod verify;
