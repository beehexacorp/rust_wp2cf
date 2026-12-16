// HTML DOM helpers on kuchikiki (html5ever + CSS selectors), plus an HTML serializer that writes what PHP's
// Dom\HTMLDocument writes: attribute values escape only & " and U+00A0, <template> contents are serialized,
// namespaced attributes keep their prefix, the parser runs with scripting off (like PHP's).
use kuchikiki::traits::*;
use html5ever::{namespace_url, ns, LocalName, QualName};
use kuchikiki::{NodeData, NodeRef, Selectors};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

pub fn parse(html: &str) -> NodeRef {
    let mut opts = kuchikiki::ParseOpts::default();
    opts.tree_builder.scripting_enabled = false;
    kuchikiki::parse_html_with_options(opts).one(html)
}

thread_local! {
    static SEL: RefCell<HashMap<String, Option<Rc<Selectors>>>> = RefCell::new(HashMap::new());
}
fn selectors(sel: &str) -> Option<Rc<Selectors>> {
    SEL.with(|c| {
        c.borrow_mut().entry(sel.to_string()).or_insert_with(|| Selectors::compile(sel).ok().map(Rc::new)).clone()
    })
}
/// querySelectorAll (descendants of root, document order). Invalid selectors match nothing.
pub fn qsa(root: &NodeRef, sel: &str) -> Vec<NodeRef> {
    let Some(s) = selectors(sel) else { return vec![] };
    root.descendants()
        .elements()
        .filter(|e| s.matches(e))
        .map(|e| e.as_node().clone())
        .collect()
}
pub fn qs(root: &NodeRef, sel: &str) -> Option<NodeRef> {
    let s = selectors(sel)?;
    root.descendants().elements().find(|e| s.matches(e)).map(|e| e.as_node().clone())
}
pub fn matches(n: &NodeRef, sel: &str) -> bool {
    let Some(s) = selectors(sel) else { return false };
    n.clone().into_element_ref().map(|e| s.matches(&e)).unwrap_or(false)
}
pub fn closest(n: &NodeRef, sel: &str) -> Option<NodeRef> {
    n.inclusive_ancestors().find(|a| matches(a, sel))
}
pub fn attr(n: &NodeRef, name: &str) -> Option<String> {
    n.as_element().and_then(|e| e.attributes.borrow().get(name).map(|s| s.to_string()))
}
pub fn has_attr(n: &NodeRef, name: &str) -> bool {
    n.as_element().map(|e| e.attributes.borrow().contains(name)).unwrap_or(false)
}
pub fn set_attr(n: &NodeRef, name: &str, v: &str) {
    if let Some(e) = n.as_element() {
        e.attributes.borrow_mut().insert(name, v.to_string());
    }
}
pub fn remove_attr(n: &NodeRef, name: &str) {
    if let Some(e) = n.as_element() {
        e.attributes.borrow_mut().remove(name);
    }
}
/// (qualified name, value) in source order
pub fn attrs(n: &NodeRef) -> Vec<(String, String)> {
    let Some(e) = n.as_element() else { return vec![] };
    let a = e.attributes.borrow();
    a.map
        .iter()
        .map(|(k, v)| {
            let name = match &v.prefix {
                Some(p) if !p.is_empty() => format!("{}:{}", p, k.local),
                _ => k.local.to_string(),
            };
            (name, v.value.clone())
        })
        .collect()
}
pub fn local_name(n: &NodeRef) -> String {
    n.as_element().map(|e| e.name.local.to_string()).unwrap_or_default()
}
pub fn child_elements(n: &NodeRef) -> Vec<NodeRef> {
    n.children().filter(|c| c.as_element().is_some()).collect()
}
pub fn parent_element(n: &NodeRef) -> Option<NodeRef> {
    n.parent().filter(|p| p.as_element().is_some())
}
pub fn same(a: &NodeRef, b: &NodeRef) -> bool {
    Rc::ptr_eq(&a.0, &b.0)
}
pub fn document_element(doc: &NodeRef) -> Option<NodeRef> {
    doc.children().find(|c| c.as_element().is_some())
}
pub fn body(doc: &NodeRef) -> Option<NodeRef> {
    document_element(doc).and_then(|h| h.children().find(|c| local_name(c) == "body" || local_name(c) == "frameset"))
}
pub fn head(doc: &NodeRef) -> Option<NodeRef> {
    document_element(doc).and_then(|h| h.children().find(|c| local_name(c) == "head"))
}
/// Node.remove()
pub fn remove(n: &NodeRef) {
    n.detach()
}
/// replaceWith(<!--text-->)
pub fn replace_with_comment(n: &NodeRef, text: &str) {
    n.insert_before(NodeRef::new_comment(text));
    n.detach();
}
pub fn element_name_is_html(n: &NodeRef) -> bool {
    n.as_element().map(|e| e.name.ns == ns!(html)).unwrap_or(false)
}

// ---------- serializer ----------
const VOID: &[&str] = &[
    "area", "base", "basefont", "bgsound", "br", "col", "embed", "frame", "hr", "img", "input", "keygen", "link", "meta",
    "param", "source", "track", "wbr",
];
const RAW_TEXT: &[&str] = &["style", "script", "xmp", "iframe", "noembed", "noframes", "plaintext"];

fn esc_text(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
    }
}
fn esc_attr_val(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '\u{a0}' => out.push_str("&nbsp;"),
            '"' => out.push_str("&quot;"),
            c => out.push(c),
        }
    }
}
fn tag_name(q: &QualName) -> String {
    q.local.to_string()
}
fn ser_children(n: &NodeRef, out: &mut String) {
    if let Some(e) = n.as_element() {
        if e.name.ns == ns!(html) && e.name.local == LocalName::from("template") {
            if let Some(tc) = &e.template_contents {
                for c in tc.children() {
                    ser_node(&c, out);
                }
            }
            return;
        }
    }
    for c in n.children() {
        ser_node(&c, out);
    }
}
fn ser_node(n: &NodeRef, out: &mut String) {
    match n.data() {
        NodeData::Element(e) => {
            let name = tag_name(&e.name);
            out.push('<');
            out.push_str(&name);
            for (k, v) in attrs(n) {
                out.push(' ');
                out.push_str(&k);
                out.push_str("=\"");
                esc_attr_val(&v, out);
                out.push('"');
            }
            out.push('>');
            if e.name.ns == ns!(html) && VOID.contains(&name.as_str()) {
                return;
            }
            ser_children(n, out);
            out.push_str("</");
            out.push_str(&name);
            out.push('>');
        }
        NodeData::Text(t) => {
            let raw = n.parent().map(|p| element_name_is_html(&p) && RAW_TEXT.contains(&local_name(&p).as_str())).unwrap_or(false);
            if raw {
                out.push_str(&t.borrow());
            } else {
                esc_text(&t.borrow(), out);
            }
        }
        NodeData::Comment(c) => {
            out.push_str("<!--");
            out.push_str(&c.borrow());
            out.push_str("-->");
        }
        NodeData::Doctype(d) => {
            out.push_str("<!DOCTYPE ");
            out.push_str(&d.name);
            out.push('>');
        }
        NodeData::ProcessingInstruction(p) => {
            let p = p.borrow();
            out.push_str("<?");
            out.push_str(&p.0);
            out.push(' ');
            out.push_str(&p.1);
            out.push('>');
        }
        NodeData::Document(_) | NodeData::DocumentFragment => ser_children(n, out),
    }
}
pub fn outer_html(n: &NodeRef) -> String {
    let mut s = String::new();
    ser_node(n, &mut s);
    s
}
pub fn inner_html(n: &NodeRef) -> String {
    let mut s = String::new();
    ser_children(n, &mut s);
    s
}
/// trim(preg_replace('/\s+/u', ' ', body(<body>html)->textContent))
pub fn text_of(html: &str) -> String {
    let d = parse(&format!("<body>{}", html));
    let t = body(&d).map(|b| b.text_contents()).unwrap_or_default();
    crate::util::php_trim(&crate::util::collapse_unicode_ws(&t)).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn serializes_like_php() {
        let d = parse("<!doctype html><html><head><title>A&amp;B</title></head><body><p title='a\"b&amp;c<d'>x&lt;y&nbsp;z</p><br><template><b>t</b></template><svg><use xlink:href=\"#i\"></use></svg><script>if(a<b){}</script></body></html>");
        let b = body(&d).unwrap();
        assert_eq!(
            inner_html(&b),
            "<p title=\"a&quot;b&amp;c<d\">x&lt;y&nbsp;z</p><br><template><b>t</b></template><svg><use xlink:href=\"#i\"></use></svg><script>if(a<b){}</script>"
        );
        assert_eq!(qsa(&d, "head title").len(), 1);
        assert!(matches(&qs(&d, "p").unwrap(), "p[title]"));
    }
    #[test]
    fn noscript_parsed_with_scripting_off() {
        let d = parse("<html><head><noscript><style>a{}</style></noscript><link rel=stylesheet href=/a.css></head><body></body></html>");
        assert_eq!(qsa(&d, "head link").len(), 1);
    }
}
