// Shared helpers: CLI args, PHP-compatible JSON, files, URLs, frontmatter, slugs, dates.
// Many helpers follow PHP semantics on purpose (byte-wise trim, ASCII \s, json_encode format), so this edition
// writes the same content/, public/ and dist/ as php_wp2cf for the same site.
use indexmap::IndexMap;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub const UA: &str = "Mozilla/5.0 (compatible; wp2cf-migrator/1.0)";

#[macro_export]
macro_rules! logmsg {
    ($($arg:tt)*) => { eprintln!("[wp2cf] {}", format!($($arg)*)) };
}

pub fn fail(msg: &str, code: i32) -> ! {
    eprintln!("{}", msg);
    std::process::exit(code)
}

// ---------- CLI ----------
/// `--key value | --key=value | --flag`; positionals in `pos`.
#[derive(Default, Debug)]
pub struct Args {
    pub opts: IndexMap<String, Option<String>>,
    pub pos: Vec<String>,
}
impl Args {
    pub fn parse(argv: &[String]) -> Args {
        let mut a = Args::default();
        let mut i = 0;
        while i < argv.len() {
            let x = &argv[i];
            if let Some(k) = x.strip_prefix("--") {
                if let Some((k, v)) = k.split_once('=') {
                    a.opts.insert(k.to_string(), Some(v.to_string()));
                } else if i + 1 < argv.len() && !argv[i + 1].starts_with("--") {
                    a.opts.insert(k.to_string(), Some(argv[i + 1].clone()));
                    i += 1;
                } else {
                    a.opts.insert(k.to_string(), None);
                }
            } else {
                a.pos.push(x.clone());
            }
            i += 1;
        }
        a
    }
    pub fn get(&self, k: &str) -> Option<&str> {
        match self.opts.get(k) {
            Some(Some(v)) => Some(v.as_str()),
            _ => None,
        }
    }
    /// PHP `!empty($a[k])`: a bare flag, or a value other than "" / "0".
    pub fn flag(&self, k: &str) -> bool {
        match self.opts.get(k) {
            Some(None) => true,
            Some(Some(v)) => !v.is_empty() && v != "0",
            None => false,
        }
    }
}

// ---------- PHP string semantics ----------
pub fn php_trim(s: &str) -> &str {
    s.trim_matches(|c| matches!(c, ' ' | '\t' | '\n' | '\r' | '\0' | '\x0B'))
}
pub fn is_php_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0B' | '\x0C' | '\r')
}
/// preg_replace('/\s+/', ' ', $s) without /u (ASCII whitespace only)
pub fn collapse_ascii_ws(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if is_php_space(c) {
            if !in_ws {
                o.push(' ');
            }
            in_ws = true;
        } else {
            o.push(c);
            in_ws = false;
        }
    }
    o
}
/// preg_replace('/\s+/u', ' ', $s): Unicode whitespace
pub fn collapse_unicode_ws(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    let mut in_ws = false;
    for c in s.chars() {
        if c.is_whitespace() {
            if !in_ws {
                o.push(' ');
            }
            in_ws = true;
        } else {
            o.push(c);
            in_ws = false;
        }
    }
    o
}
/// substr($s, 0, $n) on a char boundary
pub fn substr_bytes(s: &str, n: usize) -> &str {
    if s.len() <= n {
        return s;
    }
    let mut e = n;
    while !s.is_char_boundary(e) {
        e -= 1;
    }
    &s[..e]
}

// ---------- JSON (PHP json_encode format) ----------
pub struct JsonOpts {
    pub pretty: bool,
    pub unicode: bool, // JSON_UNESCAPED_UNICODE
}
pub fn json_encode(v: &Value, o: &JsonOpts) -> String {
    let mut s = String::new();
    enc(v, o, 0, &mut s);
    s
}
pub fn json_compact(v: &Value) -> String {
    json_encode(v, &JsonOpts { pretty: false, unicode: true })
}
pub fn json_pretty(v: &Value) -> String {
    json_encode(v, &JsonOpts { pretty: true, unicode: true })
}
fn enc_str(s: &str, o: &JsonOpts, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0C' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            '\u{2028}' | '\u{2029}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if !o.unicode && (c as u32) > 0x7F => {
                let mut b = [0u16; 2];
                for u in c.encode_utf16(&mut b) {
                    out.push_str(&format!("\\u{:04x}", u));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}
fn enc(v: &Value, o: &JsonOpts, depth: usize, out: &mut String) {
    let nl = |out: &mut String, d: usize| {
        if o.pretty {
            out.push('\n');
            for _ in 0..d {
                out.push_str("    ");
            }
        }
    };
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
                if f.fract() == 0.0 && f.abs() < 1e15 {
                    out.push_str(&format!("{}", f as i64)); // PHP: json_encode(100.0) === "100"
                } else {
                    out.push_str(&format!("{}", f));
                }
            } else {
                out.push_str(&n.to_string());
            }
        }
        Value::String(s) => enc_str(s, o, out),
        Value::Array(a) => {
            if a.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                nl(out, depth + 1);
                enc(x, o, depth + 1, out);
            }
            nl(out, depth);
            out.push(']');
        }
        Value::Object(m) => {
            // PHP arrays: an empty map is written as []
            if m.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                nl(out, depth + 1);
                enc_str(k, o, out);
                out.push(':');
                if o.pretty {
                    out.push(' ');
                }
                enc(x, o, depth + 1, out);
            }
            nl(out, depth);
            out.push('}');
        }
    }
}
/// Round like PHP round($x, 2) and return a JSON number.
pub fn round2(x: f64) -> Value {
    let r = (x * 100.0).round() / 100.0;
    serde_json::Number::from_f64(r).map(Value::Number).unwrap_or(Value::Null)
}
/// PHP truthiness of a decoded JSON value.
pub fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|f| f != 0.0).unwrap_or(false),
        Some(Value::String(s)) => !s.is_empty() && s != "0",
        Some(Value::Array(a)) => !a.is_empty(),
        Some(Value::Object(m)) => !m.is_empty(),
    }
}
pub fn vstr(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(true)) => "1".into(),
        _ => String::new(),
    }
}

// ---------- files ----------
pub fn read_json(p: &str) -> Option<Value> {
    let s = fs::read_to_string(p).ok()?;
    serde_json::from_str(&s).ok()
}
pub fn write_bytes(p: &str, v: &[u8]) {
    if let Some(d) = Path::new(p).parent() {
        if !d.is_dir() && fs::create_dir_all(d).is_err() && !d.is_dir() {
            fail(&format!("cannot create folder {} (a file with that name exists?)", d.display()), 1);
        }
    }
    if fs::write(p, v).is_err() {
        fail(&format!("cannot write {}", p), 1);
    }
}
pub fn write_file(p: &str, v: &str) {
    write_bytes(p, v.as_bytes())
}
pub fn write_json(p: &str, v: &Value) {
    write_file(p, &(json_pretty(v) + "\n"))
}
pub fn rrmdir(d: &str) {
    if Path::new(d).is_dir() {
        let _ = fs::remove_dir_all(d);
    }
}
/// All files below dir: "/a/b" => size, sorted.
pub fn list_files(dir: &str) -> BTreeMap<String, u64> {
    let mut o = BTreeMap::new();
    fn walk(base: &Path, cur: &Path, o: &mut BTreeMap<String, u64>) {
        if let Ok(rd) = fs::read_dir(cur) {
            for e in rd.flatten() {
                let p = e.path();
                let ft = match e.file_type() {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                if ft.is_dir() || (ft.is_symlink() && p.is_dir()) {
                    walk(base, &p, o);
                } else if let Ok(m) = fs::metadata(&p) {
                    if m.is_file() {
                        let rel = p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/");
                        o.insert(format!("/{}", rel), m.len());
                    }
                }
            }
        }
    }
    let b = Path::new(dir);
    if b.is_dir() {
        walk(b, b, &mut o);
    }
    o
}
pub fn copy_tree(src: &str, dst: &str) {
    for rel in list_files(src).keys() {
        let to = format!("{}{}", dst, rel);
        if let Some(d) = Path::new(&to).parent() {
            if !d.is_dir() && fs::create_dir_all(d).is_err() {
                fail(&format!("cannot create folder {} (a file with that name exists?)", d.display()), 1);
            }
        }
        if fs::copy(format!("{}{}", src, rel), &to).is_err() {
            fail(&format!("cannot copy {}{} to {}", src, rel, to), 1);
        }
    }
}
pub fn realpath_or(p: &str) -> String {
    fs::canonicalize(p).map(|x| x.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string())
}

/// Frontmatter: `key: <json>` lines (JSON ⊂ YAML), nulls skipped.
pub fn frontmatter(obj: &[(&str, Value)], body: &str) -> String {
    let mut lines = vec![];
    for (k, v) in obj {
        if !v.is_null() {
            lines.push(format!("{}: {}", k, json_compact(v)));
        }
    }
    format!("---\n{}\n---\n{}\n", lines.join("\n"), body)
}
pub fn parse_frontmatter(raw: &str) -> (IndexMap<String, Value>, String) {
    let re = regex::Regex::new(r"(?s)\A---\r?\n(.*?)\r?\n---\r?\n?").unwrap();
    let Some(m) = re.captures(raw) else { return (IndexMap::new(), raw.to_string()) };
    let line_re = regex::Regex::new(r"^([A-Za-z0-9_]+):[ \t\n\x0B\x0C\r]*(.*)$").unwrap();
    let mut fm = IndexMap::new();
    for line in m[1].split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if let Some(mm) = line_re.captures(line) {
            fm.insert(mm[1].to_string(), serde_json::from_str(&mm[2]).unwrap_or(Value::Null));
        }
    }
    (fm, raw[m.get(0).unwrap().end()..].to_string())
}

// ---------- URLs ----------
pub fn site_hosts(origin: &str) -> Vec<String> {
    let h = parse_url(origin).map(|u| u.host).unwrap_or_default();
    let h = h.strip_prefix("www.").unwrap_or(&h).to_string();
    vec![h.clone(), format!("www.{}", h)]
}
#[derive(Clone, Debug, Default)]
pub struct Url {
    pub scheme: String,
    pub host: String,
    pub port: Option<String>,
    pub path: Option<String>,
    pub query: Option<String>,
    pub fragment: Option<String>,
}
/// Minimal parse_url for absolute http(s) URLs (scheme://[user@]host[:port][/path][?query][#fragment]).
pub fn parse_url(u: &str) -> Option<Url> {
    let (scheme, rest) = u.split_once("://")?;
    if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c)) {
        return None;
    }
    let (rest, fragment) = match rest.split_once('#') {
        Some((a, b)) => (a, Some(b.to_string())),
        None => (rest, None),
    };
    let (rest, query) = match rest.split_once('?') {
        Some((a, b)) => (a, Some(b.to_string())),
        None => (rest, None),
    };
    let (auth, path) = match rest.find('/') {
        Some(i) => (&rest[..i], Some(rest[i..].to_string())),
        None => (rest, None),
    };
    let auth = auth.rsplit_once('@').map(|x| x.1).unwrap_or(auth);
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) if !h.contains(']') || h.ends_with(']') => (h, Some(p.to_string())),
        _ => (auth, None),
    };
    if host.is_empty() {
        return None;
    }
    Some(Url {
        scheme: scheme.to_string(),
        host: host.to_string(),
        port: port.filter(|p| !p.is_empty()),
        path,
        query: query.filter(|q| !q.is_empty()),
        fragment: fragment.filter(|f| !f.is_empty()),
    })
}
pub fn origin_of(u: &Url) -> String {
    format!("{}://{}{}", u.scheme, u.host, u.port.as_ref().map(|p| format!(":{}", p)).unwrap_or_default())
}

/// html_entity_decode (ENT_QUOTES | ENT_HTML401): numeric references and the common HTML 4 names.
pub fn html_entity_decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut o = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        o.push_str(&rest[..i]);
        rest = &rest[i..];
        let end = rest[1..].find(';').map(|j| j + 1);
        let mut done = false;
        if let Some(e) = end {
            let name = &rest[1..e];
            if e <= 33 {
                let ch: Option<char> = if let Some(n) = name.strip_prefix('#') {
                    let v = if let Some(h) = n.strip_prefix('x').or_else(|| n.strip_prefix('X')) {
                        u32::from_str_radix(h, 16).ok()
                    } else {
                        n.parse::<u32>().ok()
                    };
                    v.and_then(char::from_u32)
                } else {
                    named_entity(name)
                };
                if let Some(c) = ch {
                    o.push(c);
                    rest = &rest[e + 1..];
                    done = true;
                }
            }
        }
        if !done {
            o.push('&');
            rest = &rest[1..];
        }
    }
    o.push_str(rest);
    o
}
fn named_entity(n: &str) -> Option<char> {
    Some(match n {
        "amp" => '&', "lt" => '<', "gt" => '>', "quot" => '"', "nbsp" => '\u{a0}', "copy" => '©', "reg" => '®',
        "trade" => '™', "hellip" => '…', "ndash" => '–', "mdash" => '—', "lsquo" => '‘', "rsquo" => '’',
        "ldquo" => '“', "rdquo" => '”', "laquo" => '«', "raquo" => '»', "middot" => '·', "bull" => '•',
        "deg" => '°', "euro" => '€', "pound" => '£', "yen" => '¥', "cent" => '¢', "sect" => '§', "para" => '¶',
        "times" => '×', "divide" => '÷', "iexcl" => '¡', "iquest" => '¿', "shy" => '\u{ad}', "acute" => '´',
        "uml" => '¨', "ordf" => 'ª', "ordm" => 'º', "plusmn" => '±', "frac12" => '½', "frac14" => '¼',
        "frac34" => '¾', "sup1" => '¹', "sup2" => '²', "sup3" => '³', "micro" => 'µ', "hearts" => '♥',
        "larr" => '←', "rarr" => '→', "uarr" => '↑', "darr" => '↓', "prime" => '′', "Prime" => '″',
        "sbquo" => '‚', "bdquo" => '„', "dagger" => '†', "Dagger" => '‡', "permil" => '‰', "lsaquo" => '‹',
        "rsaquo" => '›', "ensp" => '\u{2002}', "emsp" => '\u{2003}', "thinsp" => '\u{2009}', "zwnj" => '\u{200c}',
        "zwj" => '\u{200d}', "lrm" => '\u{200e}', "rlm" => '\u{200f}',
        "agrave" => 'à', "aacute" => 'á', "acirc" => 'â', "atilde" => 'ã', "auml" => 'ä', "egrave" => 'è',
        "eacute" => 'é', "ecirc" => 'ê', "igrave" => 'ì', "iacute" => 'í', "ograve" => 'ò', "oacute" => 'ó',
        "ocirc" => 'ô', "otilde" => 'õ', "ouml" => 'ö', "ugrave" => 'ù', "uacute" => 'ú', "uuml" => 'ü',
        "yacute" => 'ý', "ccedil" => 'ç', "ntilde" => 'ñ', "szlig" => 'ß',
        "Agrave" => 'À', "Aacute" => 'Á', "Acirc" => 'Â', "Atilde" => 'Ã', "Egrave" => 'È', "Eacute" => 'É',
        "Ecirc" => 'Ê', "Igrave" => 'Ì', "Iacute" => 'Í', "Ograve" => 'Ò', "Oacute" => 'Ó', "Ocirc" => 'Ô',
        "Otilde" => 'Õ', "Ugrave" => 'Ù', "Uacute" => 'Ú', "Yacute" => 'Ý',
        _ => return None,
    })
}

fn is_scheme_prefix(u: &str) -> bool {
    // ^[a-z][a-z0-9+.-]*://
    let Some(i) = u.find("://") else { return false };
    let s = &u[..i];
    let mut ch = s.chars();
    matches!(ch.next(), Some(c) if c.is_ascii_alphabetic()) && ch.all(|c| c.is_ascii_alphanumeric() || "+.-".contains(c))
}
/// Resolve u against base like new URL(u, base). Returns parsed parts or None.
pub fn resolve_url(u: &str, base: &str) -> Option<Url> {
    let mut u = php_trim(&html_entity_decode(u)).to_string();
    let lower = u.to_ascii_lowercase();
    if u.is_empty() || ["mailto:", "tel:", "javascript:", "data:", "sms:"].iter().any(|p| lower.starts_with(p)) {
        return None;
    }
    if u.starts_with("//") {
        let sch = parse_url(base).map(|b| b.scheme).filter(|s| !s.is_empty()).unwrap_or_else(|| "https".into());
        u = format!("{}:{}", sch, u);
    }
    let b = parse_url(base)?;
    if !is_scheme_prefix(&u) {
        let origin = origin_of(&b);
        let bpath = b.path.clone().unwrap_or_else(|| "/".into());
        if u.starts_with('/') {
            u = origin + &u;
        } else if u.starts_with('?') {
            u = origin + &bpath + &u;
        } else if u.starts_with('#') {
            u = format!("{}{}{}{}", origin, bpath, b.query.as_ref().map(|q| format!("?{}", q)).unwrap_or_default(), u);
        } else {
            let dir = match bpath.rfind('/') {
                Some(i) => &bpath[..=i],
                None => "",
            };
            u = format!("{}{}{}", origin, dir, u);
        }
    }
    let mut p = parse_url(&u)?;
    let sch = p.scheme.to_ascii_lowercase();
    if sch != "http" && sch != "https" {
        return None;
    }
    let path = p.path.clone().unwrap_or_else(|| "/".into());
    let mut segs: Vec<&str> = vec![];
    for s in path.split('/') {
        if s == ".." {
            segs.pop();
        } else if s != "." {
            segs.push(s);
        }
    }
    let mut path = segs.join("/");
    if !path.starts_with('/') {
        path = format!("/{}", path.trim_start_matches('/'));
    }
    p.path = Some(path);
    p.host = p.host.to_lowercase();
    Some(p)
}
/// Path of a URL if it belongs to the site, else None. Keeps the trailing slash, drops query/hash.
pub fn site_path(u: &str, base: &str, hosts: &[String]) -> Option<String> {
    let p = resolve_url(u, base)?;
    if !hosts.iter().any(|h| *h == p.host) {
        return None;
    }
    decoded_path(p.path.as_deref().unwrap_or("/"))
}
pub fn rawurldecode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut o = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let h = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|x| u8::from_str_radix(x, 16).ok());
            if let Some(v) = h {
                o.push(v);
                i += 3;
                continue;
            }
        }
        o.push(b[i]);
        i += 1;
    }
    o
}
pub fn rawurldecode_str(s: &str) -> String {
    String::from_utf8_lossy(&rawurldecode(s)).into_owned()
}
pub fn urldecode(s: &str) -> String {
    rawurldecode_str(&s.replace('+', " "))
}
pub fn rawurlencode(s: &str) -> String {
    let mut o = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' || b == b'~' {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{:02X}", b));
        }
    }
    o
}
/// implode('/', array_map('rawurlencode', explode('/', $p)))
pub fn enc_path(p: &str) -> String {
    p.split('/').map(rawurlencode).collect::<Vec<_>>().join("/")
}
/// Percent-decode a URL path and remove dot segments again, so an encoded "%2E%2E%2F" cannot climb out of the
/// site root (the path is used for file names). None for paths with NUL bytes.
pub fn decoded_path(path: &str) -> Option<String> {
    let d = rawurldecode_str(path);
    if d.contains('\0') {
        return None;
    }
    let mut segs: Vec<&str> = vec![];
    for s in d.split('/') {
        if s == ".." {
            if segs.len() > 1 {
                segs.pop();
            }
        } else if s != "." {
            segs.push(s);
        }
    }
    let d = segs.join("/");
    Some(if !d.starts_with('/') { format!("/{}", d.trim_start_matches('/')) } else { d })
}

pub const CONTENT_QUERY: &str =
    r"^(query-[0-9]+-page|paged|page|page_id|p|cat|tag|author|m|year|monthnum|day|cpage|e-page-[A-Za-z0-9_-]+|product-page)$";
thread_local! {
    static CQ_RE: regex::Regex = regex::Regex::new(CONTENT_QUERY).unwrap();
    static VAL_RE: regex::Regex = regex::Regex::new(r"^[A-Za-z0-9_-]+$").unwrap();
}
pub fn is_content_query(k: &str) -> bool {
    CQ_RE.with(|r| r.is_match(k))
}
#[derive(Clone, Debug)]
pub struct QueryPath {
    pub from: String,
    pub to: String,
    pub base: String,
    pub key: String,
}
/// Static path for a same-site URL whose query string selects content, else None:
/// /blogs/?query-9-page=2 → from '/blogs/?query-9-page=2', to '/blogs/query-9-page/2/', base '/blogs/', key 'query-9-page=2'
pub fn query_path(u: &str, base: &str, hosts: &[String]) -> Option<QueryPath> {
    let p = resolve_url(u, base)?;
    if !hosts.iter().any(|h| *h == p.host) {
        return None;
    }
    let q = p.query.as_ref()?;
    let mut kept: Vec<(String, String)> = parse_str_pairs(q)
        .into_iter()
        .filter(|(k, v)| is_content_query(k) && VAL_RE.with(|r| r.is_match(v)))
        .collect();
    if kept.is_empty() {
        return None;
    }
    kept.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let base_path = decoded_path(p.path.as_deref().unwrap_or("/"))?;
    let key = kept.iter().map(|(k, v)| format!("{}={}", k, v)).collect::<Vec<_>>().join("&");
    let dir = if base_path.ends_with('/') { base_path.clone() } else { format!("{}/", base_path) };
    let tail: String = kept
        .iter()
        .map(|(k, v)| if k == "paged" || k == "page" { format!("page/{}/", v) } else { format!("{}/{}/", k, v) })
        .collect();
    Some(QueryPath { from: format!("{}?{}", base_path, key), to: format!("{}{}", dir, tail), base: base_path, key })
}
pub fn parse_str_pairs(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| match p.split_once('=') {
            Some((k, v)) => (urldecode(k), urldecode(v)),
            None => (urldecode(p), String::new()),
        })
        .collect()
}

/// Rewrite absolute same-site URLs to root-relative: https://site.com/a -> /a ; https:\/\/site.com\/a -> \/a
/// (same matches as the PHP regexes, done by hand: they need look-behind/look-ahead)
pub fn relativize(s: &str, hosts: &[String]) -> String {
    let mut s = s.to_string();
    for h in hosts {
        s = relativize_escaped(&s, h);
        s = relativize_plain(&s, h);
    }
    s
}
fn after_ok(b: &[u8], i: usize) -> bool {
    // (?=["'\s?#)<,]|$)  ($ = end, or before a final newline)
    i == b.len() || (i == b.len() - 1 && b[i] == b'\n') || matches!(b[i], b'"' | b'\'' | b' ' | b'\t' | b'\n' | b'\x0B' | b'\x0C' | b'\r' | b'?' | b'#' | b')' | b'<' | b',')
}
fn relativize_escaped(s: &str, h: &str) -> String {
    // https?:\\\/\\\/HOST(?:\\\/|(?=...))  →  \/
    let needle = format!(":\\/\\/{}", h);
    if !s.contains(&needle) {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut o = String::with_capacity(s.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(rel) = s[from..].find(&needle) {
        let i = from + rel; // index of ':'
        let start = if i >= 5 && &s[i - 5..i] == "https" { Some(i - 5) } else if i >= 4 && &s[i - 4..i] == "http" { Some(i - 4) } else { None };
        let hend = i + needle.len();
        if let Some(st) = start.filter(|&st| st >= last) {
            if s[hend..].starts_with("\\/") {
                o.push_str(&s[last..st]);
                o.push_str("\\/");
                last = hend + 2;
                from = last;
                continue;
            } else if after_ok(b, hend) {
                o.push_str(&s[last..st]);
                o.push_str("\\/");
                last = hend;
                from = last;
                continue;
            }
        }
        from = i + 1;
    }
    o.push_str(&s[last..]);
    o
}
fn relativize_plain(s: &str, h: &str) -> String {
    // (?<![\w.-])(?:https?:)?\/\/HOST(?:\/|(?=...))  →  /
    let needle = format!("//{}", h);
    if !s.contains(&needle) {
        return s.to_string();
    }
    let b = s.as_bytes();
    let behind_ok = |st: usize| st == 0 || !(b[st - 1].is_ascii_alphanumeric() || matches!(b[st - 1], b'_' | b'.' | b'-'));
    let mut o = String::with_capacity(s.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(rel) = s[from..].find(&needle) {
        let i = from + rel;
        let hend = i + needle.len();
        let consumed = if s[hend..].starts_with('/') { Some(hend + 1) } else if after_ok(b, hend) { Some(hend) } else { None };
        if let Some(end) = consumed {
            let mut starts = vec![];
            if i >= 6 && &s[i - 6..i] == "https:" {
                starts.push(i - 6);
            } else if i >= 5 && &s[i - 5..i] == "http:" {
                starts.push(i - 5);
            }
            starts.push(i);
            if let Some(st) = starts.into_iter().find(|&st| st >= last && behind_ok(st)) {
                o.push_str(&s[last..st]);
                o.push('/');
                last = end;
                from = end;
                continue;
            }
        }
        from = i + 1;
    }
    o.push_str(&s[last..]);
    o
}

pub fn slugify(s: &str) -> String {
    use unicode_normalization::char::is_combining_mark;
    use unicode_normalization::UnicodeNormalization;
    let s = s.to_lowercase().replace('đ', "d");
    let s: String = s.nfd().filter(|c| !is_combining_mark(*c)).collect();
    let mut o = String::new();
    let mut dash = false;
    for c in s.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            o.push(c);
            dash = false;
        } else if !dash {
            o.push('-');
            dash = true;
        }
    }
    let o = o.trim_matches('-');
    let o = substr_bytes(o, 80).to_string();
    if o.is_empty() { "item".into() } else { o }
}
/// base_convert(substr(sha1($s), 0, 12), 16, 36)
pub fn hash36(s: &str) -> String {
    let hex = sha1_smol::Sha1::from(s).digest().to_string();
    let mut n = u64::from_str_radix(&hex[..12], 16).unwrap();
    if n == 0 {
        return "0".into();
    }
    let digits = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut o = vec![];
    while n > 0 {
        o.push(digits[(n % 36) as usize]);
        n /= 36;
    }
    o.reverse();
    String::from_utf8(o).unwrap()
}
pub fn esc_html(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}
pub fn esc_attr(s: &str) -> String {
    s.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;").replace('>', "&gt;")
}

pub struct Workspace {
    pub root: String,
    pub survey: String,
    pub raw: String,
    pub content: String,
    pub data: String,
    pub public: String,
}
pub fn workspace(dir: &str) -> Workspace {
    Workspace {
        root: dir.to_string(),
        survey: format!("{}/migration/survey.json", dir),
        raw: format!("{}/migration/raw", dir),
        content: format!("{}/content", dir),
        data: format!("{}/content/_data", dir),
        public: format!("{}/public", dir),
    }
}

// ---------- dates ----------
fn days_to_civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = (z - era * 146097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}
fn civil_to_days(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let mp = if m > 2 { m - 3 } else { m + 9 } as u64;
    let doy = (153 * mp + 2) / 5 + d as u64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe as i64 - 719468
}
pub fn now_epoch() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}
/// gmdate('c')
pub fn gmdate_c(t: i64) -> String {
    let (y, m, d) = days_to_civil(t.div_euclid(86400));
    let s = t.rem_euclid(86400);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}+00:00", y, m, d, s / 3600, s % 3600 / 60, s % 60)
}
/// gmdate('D, d M Y H:i:s', t)
pub fn gmdate_rfc(t: i64) -> String {
    let days = t.div_euclid(86400);
    let (y, m, d) = days_to_civil(days);
    let s = t.rem_euclid(86400);
    let wd = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"][days.rem_euclid(7) as usize];
    let mn = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"][(m - 1) as usize];
    format!("{}, {:02} {} {:04} {:02}:{:02}:{:02}", wd, d, mn, y, s / 3600, s % 3600 / 60, s % 60)
}
/// strtotime for ISO 8601 dates as WordPress writes them ("2026-06-01T13:10:00Z", optional offset).
pub fn parse_iso(s: &str) -> Option<i64> {
    let re = regex::Regex::new(r"^(\d{4})-(\d{2})-(\d{2})(?:[T ](\d{2}):(\d{2})(?::(\d{2}))?(?:\.\d+)?)?(Z|[+-]\d{2}:?\d{2})?$").unwrap();
    let c = re.captures(s.trim())?;
    let n = |i: usize| c.get(i).map(|m| m.as_str().parse::<i64>().unwrap_or(0)).unwrap_or(0);
    let mut t = civil_to_days(n(1), n(2) as u32, n(3) as u32) * 86400 + n(4) * 3600 + n(5) * 60 + n(6);
    if let Some(z) = c.get(7).map(|m| m.as_str()).filter(|z| *z != "Z") {
        let sign = if z.starts_with('-') { -1 } else { 1 };
        let digits: String = z[1..].chars().filter(|c| c.is_ascii_digit()).collect();
        let off = digits[..2].parse::<i64>().unwrap_or(0) * 3600 + digits[2..].parse::<i64>().unwrap_or(0) * 60;
        t -= sign * off;
    }
    Some(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn hosts() -> Vec<String> {
        site_hosts("https://example.com")
    }
    #[test]
    fn hash36_matches_php() {
        // php -r 'echo base_convert(substr(sha1("abc"),0,12),16,36);'
        assert_eq!(hash36("abc"), "1u3lq4pcee");
    }
    #[test]
    fn relativize_urls() {
        let h = hosts();
        assert_eq!(relativize(r#"<a href="https://example.com/a">"#, &h), r#"<a href="/a">"#);
        assert_eq!(relativize(r#"<a href="https://www.example.com">"#, &h), r#"<a href="/">"#);
        assert_eq!(relativize(r#"{"u":"https:\/\/example.com\/x"}"#, &h), r#"{"u":"\/x"}"#);
        assert_eq!(relativize("https://example.com.evil.net/x", &h), "https://example.com.evil.net/x");
        assert_eq!(relativize("x//example.com/a", &h), "x//example.com/a");
        assert_eq!(relativize("url(//example.com/a.png)", &h), "url(/a.png)");
    }
    #[test]
    fn resolve_and_paths() {
        let h = hosts();
        assert_eq!(site_path("../x/./y", "https://example.com/a/b/c", &h).unwrap(), "/a/x/y");
        assert_eq!(site_path("/%2E%2E/%2E%2E/etc", "https://example.com/", &h).unwrap(), "/etc");
        assert_eq!(site_path("https://other.com/a", "https://example.com/", &h), None);
        assert_eq!(site_path("mailto:x@y", "https://example.com/", &h), None);
        assert_eq!(site_path("/b%C3%A0i/", "https://example.com/", &h).unwrap(), "/bài/");
    }
    #[test]
    fn query_paths() {
        let q = query_path("/blogs/?query-9-page=2&utm_source=x", "https://example.com/", &hosts()).unwrap();
        assert_eq!(q.to, "/blogs/query-9-page/2/");
        assert_eq!(q.from, "/blogs/?query-9-page=2");
        assert_eq!(query_path("/?paged=3", "https://example.com/", &hosts()).unwrap().to, "/page/3/");
        assert!(query_path("/?s=hello", "https://example.com/", &hosts()).is_none());
    }
    #[test]
    fn json_like_php() {
        let v: Value = serde_json::from_str(r#"{"a":[],"b":{},"c":"x/y é\u2028","d":[1,2]}"#).unwrap();
        assert_eq!(json_compact(&v), "{\"a\":[],\"b\":[],\"c\":\"x/y é\\u2028\",\"d\":[1,2]}");
        assert_eq!(json_pretty(&serde_json::json!({"k": [1]})), "{\n    \"k\": [\n        1\n    ]\n}");
        assert_eq!(json_encode(&serde_json::json!("é"), &JsonOpts { pretty: false, unicode: false }), "\"\\u00e9\"");
    }
    #[test]
    fn frontmatter_roundtrip() {
        let s = frontmatter(&[("permalink", Value::from("/a/")), ("x", Value::Null), ("t", Value::from("Tí"))], "<p>b</p>");
        let (fm, body) = parse_frontmatter(&s);
        assert_eq!(fm["permalink"], "/a/");
        assert_eq!(fm["t"], "Tí");
        assert!(!fm.contains_key("x"));
        assert_eq!(body, "<p>b</p>\n");
    }
    #[test]
    fn slugs_and_dates() {
        assert_eq!(slugify("Bài viết tiếng Việt – Đà Nẵng"), "bai-viet-tieng-viet-da-nang");
        assert_eq!(slugify("///"), "item");
        let t = parse_iso("2026-06-01T13:10:00Z").unwrap();
        assert_eq!(gmdate_rfc(t), "Mon, 01 Jun 2026 13:10:00");
        assert_eq!(gmdate_c(t), "2026-06-01T13:10:00+00:00");
    }
}
