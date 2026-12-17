//! Parse a USLM XML file of US Code Title 26 into hierarchy, chunks and references.
//!
//! Outputs (JSON Lines, one record per line) in the build folder:
//!
//!   provisions.jsonl   every structural unit: title, subtitle, chapter, subchapter,
//!                      part, subpart and section, with its parent
//!   sections.jsonl     each section with its full operative text
//!   chunks.jsonl       each section split into retrieval-sized chunks
//!   references.jsonl   every citation, attributed to the chunk (operative text)
//!                      or section (notes) it appears in
//!   stats.json         counts
//!
//! Statutory and editorial notes (amendment history, effective dates etc.) are kept
//! out of the operative text. Linked references found in them are still extracted,
//! with context "note", so they can be loaded or ignored separately.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufWriter, Write};
use std::path::Path;
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use fancy_regex::Regex;
use roxmltree::{Document, Node, ParsingOptions};
use serde::Serialize;
use serde_json::{json, Value};

use crate::cite;
use crate::model::{Chunk, Provision, Ref, Section};

/// Big units above the section.
const HIERARCHY: [&str; 8] = ["title", "subtitle", "chapter", "subchapter", "part", "subpart", "division", "subdivision"];
/// Units below the section.
pub(crate) const SUBDIVISIONS: [&str; 8] = ["subsection", "paragraph", "subparagraph", "clause", "subclause", "item", "subitem", "subsubitem"];
/// Elements never treated as operative text.
const NON_OPERATIVE: [&str; 6] = ["notes", "note", "sourceCredit", "toc", "meta", "layout"];

pub const DEFAULT_MAX_CHARS: usize = 6000;

pub(crate) fn local<'a>(n: &Node<'a, '_>) -> &'a str {
    n.tag_name().name()
}

pub(crate) fn non_operative(name: &str) -> bool {
    NON_OPERATIVE.contains(&name)
}

/// Whitespace as Python's `str.isspace` sees it.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Collapse runs of whitespace to one space and trim.
pub fn norm(s: &str) -> String {
    s.split(is_space).filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// All text inside an element, untouched.
pub(crate) fn raw_text(n: &Node) -> String {
    n.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect()
}

fn text_of(n: &Node) -> String {
    norm(&raw_text(n))
}

pub(crate) fn elements<'a, 'i>(n: &Node<'a, 'i>) -> impl Iterator<Item = Node<'a, 'i>> {
    n.children().filter(|c| c.is_element())
}

pub(crate) fn child<'a, 'i>(n: &Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    elements(n).find(|c| local(c) == name)
}

pub(crate) fn num_of(n: &Node) -> String {
    match child(n, "num") {
        None => String::new(),
        Some(c) => match c.attribute("value") {
            Some(v) if !v.is_empty() => v.trim().to_string(),
            _ => text_of(&c).trim().to_string(),
        },
    }
}

fn num_label(n: &Node) -> String {
    child(n, "num").map(|c| text_of(&c)).unwrap_or_default()
}

pub(crate) fn heading_of(n: &Node) -> String {
    child(n, "heading")
        .map(|h| text_of(&h).trim_end_matches([' ', '.', '\u{2014}', '-']).to_string())
        .unwrap_or_default()
}

pub(crate) fn attr(n: &Node, name: &str) -> Option<String> {
    n.attribute(name).filter(|v| !v.is_empty()).map(str::to_string)
}

fn chars(s: &str) -> usize {
    s.chars().count()
}

// --------------------------------------------------------------------------
// Reference targets
// --------------------------------------------------------------------------
const UNIT_PREFIXES: [(&str, &str); 6] =
    [("sch", "subchapter"), ("spt", "subpart"), ("st", "subtitle"), ("ch", "chapter"), ("pt", "part"), ("d", "division")];

static RE_USC_HREF: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/us/usc/t([0-9A-Za-z]+)(/.*)?$").unwrap());
static RE_SEC_SEG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^s\d").unwrap());
static RE_TITLE_NO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^/us/usc/t([0-9A-Za-z]+)").unwrap());

pub struct Target {
    pub target_kind: String,
    pub target_id: String,
    pub target_type: String,
    pub target_title: Option<String>,
    pub pinpoint: String,
}

/// Classify a USLM href and work out what it points at.
///
///   /us/usc/t26/s401/k/2  -> section /us/usc/t26/s401, pinpoint (k)(2)
///   /us/usc/t42/ch7       -> chapter /us/usc/t42/ch7
///   /us/pl/115/97         -> public law
///   /us/stat/131/2054     -> Statutes at Large
pub fn parse_href(href: &str) -> Target {
    let href = href.trim();
    if let Ok(Some(m)) = RE_USC_HREF.captures(href) {
        let title = m[1].to_string();
        let segs: Vec<&str> = m.get(2).map(|g| g.as_str()).unwrap_or("").split('/').filter(|s| !s.is_empty()).collect();
        let mut ident = format!("/us/usc/t{title}");
        let mut unit_type = "title";
        let mut rest: Vec<&str> = Vec::new();
        for (i, seg) in segs.iter().enumerate() {
            if RE_SEC_SEG.is_match(seg).unwrap_or(false) {
                ident.push('/');
                ident.push_str(seg);
                unit_type = "section";
                rest = segs[i + 1..].to_vec();
                break;
            }
            match UNIT_PREFIXES.iter().find(|(p, _)| seg.starts_with(p) && seg.len() > p.len()) {
                Some((_, kind)) => {
                    ident.push('/');
                    ident.push_str(seg);
                    unit_type = kind;
                }
                None => {
                    rest = segs[i..].to_vec();
                    break;
                }
            }
        }
        let pinpoint = if unit_type == "section" {
            rest.iter().map(|p| format!("({p})")).collect()
        } else {
            rest.join("/")
        };
        return Target { target_kind: "usc".into(), target_id: ident, target_type: unit_type.into(), target_title: Some(title), pinpoint };
    }
    for (prefix, kind) in [
        ("/us/pl/", "public-law"),
        ("/us/stat/", "statute-at-large"),
        ("/us/act/", "act"),
        ("/us/cfr/", "cfr"),
        ("/us/fr/", "federal-register"),
    ] {
        if href.starts_with(prefix) {
            return Target {
                target_kind: kind.into(),
                target_id: href.trim_end_matches('/').into(),
                target_type: kind.into(),
                target_title: None,
                pinpoint: String::new(),
            };
        }
    }
    Target { target_kind: "other".into(), target_id: href.into(), target_type: "other".into(), target_title: None, pinpoint: String::new() }
}

fn with_target(mut r: Ref) -> Ref {
    let t = parse_href(&r.href);
    r.target_kind = t.target_kind;
    r.target_id = t.target_id;
    r.target_type = t.target_type;
    r.target_title = t.target_title;
    r.pinpoint = t.pinpoint;
    r
}

fn href_ref(n: &Node, unit_id: &str, context: &str) -> Ref {
    Ref {
        href: n.attribute("href").unwrap_or("").to_string(),
        ref_text: text_of(n),
        source_unit: unit_id.to_string(),
        context: context.to_string(),
        method: "href".into(),
        ..Default::default()
    }
}

fn is_href_ref(n: &Node) -> bool {
    local(n) == "ref" && n.attribute("href").is_some_and(|h| !h.is_empty())
}

// --------------------------------------------------------------------------
// Section body -> atoms (lines) -> chunks
// --------------------------------------------------------------------------
#[derive(Debug, Clone)]
pub struct Atom {
    /// subdivision identifiers from the section down
    pub path: Vec<String>,
    pub depth: usize,
    pub text: String,
    pub refs: Vec<Ref>,
    /// text with <ref> links blanked, for plain-text citation search
    pub masked: String,
    /// element names along path
    pub kinds: Vec<String>,
}

fn collect_refs(n: &Node, unit_id: &str, context: &str) -> Vec<Ref> {
    n.descendants().filter(|d| d.is_element() && is_href_ref(d)).map(|d| href_ref(&d, unit_id, context)).collect()
}

/// Text of a content element, leaving out inline notes and footnotes.
/// Returns (text, masked) where masked has each <ref href> link replaced by a marker.
fn segment_text(el: &Node) -> (String, String) {
    fn walk(n: &Node, parts: &mut String, masked: &mut String) {
        for c in n.children() {
            if c.is_text() {
                let t = c.text().unwrap_or("");
                parts.push_str(t);
                masked.push_str(t);
                continue;
            }
            if !c.is_element() {
                continue;
            }
            let name = local(&c);
            if non_operative(name) {
                continue;
            }
            if name == "ref" && !is_href_ref(&c) {
                let footnote = c.attribute("class").unwrap_or("").contains("footnoteRef") || attr(&c, "idref").is_some();
                if footnote {
                    continue; // footnote marker: drop the number, keep what follows
                }
            }
            if is_href_ref(&c) {
                parts.push_str(&raw_text(&c));
                masked.push_str(&format!(" {} ", cite::MASK));
            } else {
                walk(&c, parts, masked);
            }
        }
    }
    let (mut parts, mut masked) = (String::new(), String::new());
    let name = local(el);
    if non_operative(name) {
        return (String::new(), String::new());
    }
    if name == "ref" && !is_href_ref(el) && (el.attribute("class").unwrap_or("").contains("footnoteRef") || attr(el, "idref").is_some()) {
        return (String::new(), String::new());
    }
    if is_href_ref(el) {
        parts.push_str(&raw_text(el));
        masked.push_str(&format!(" {} ", cite::MASK));
    } else {
        walk(el, &mut parts, &mut masked);
    }
    (norm(&parts), norm(&masked))
}

fn segment_refs(el: &Node, unit_id: &str) -> Vec<Ref> {
    fn walk(n: &Node, unit_id: &str, out: &mut Vec<Ref>) {
        if non_operative(local(n)) {
            return;
        }
        if is_href_ref(n) {
            out.push(href_ref(n, unit_id, "text"));
        }
        for c in elements(n) {
            walk(&c, unit_id, out);
        }
    }
    let mut out = Vec::new();
    walk(el, unit_id, &mut out);
    out
}

pub fn body_atoms(el: &Node, path: &[String], depth: usize, kinds: &[String]) -> Vec<Atom> {
    let mut atoms: Vec<Atom> = Vec::new();
    let unit_id = path.last().cloned().unwrap_or_else(|| el.attribute("identifier").unwrap_or("").to_string());
    let heading = heading_of(el);
    if depth > 0 {
        // a subdivision: emit its label line
        let label = [num_label(el), heading.clone()].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" ");
        if !label.is_empty() {
            atoms.push(Atom { path: path.to_vec(), depth, text: label.clone(), refs: vec![], masked: label, kinds: kinds.to_vec() });
        }
    }
    for c in elements(el) {
        let name = local(&c);
        if name == "num" || name == "heading" || non_operative(name) {
            continue;
        }
        if SUBDIVISIONS.contains(&name) {
            let cid = attr(&c, "identifier").unwrap_or_else(|| format!("{unit_id}/{}", num_of(&c)));
            let mut p = path.to_vec();
            p.push(cid);
            let mut k = kinds.to_vec();
            k.push(name.to_string());
            atoms.extend(body_atoms(&c, &p, depth + 1, &k));
        } else {
            let (t, mk) = segment_text(&c);
            if !t.is_empty() {
                atoms.push(Atom { path: path.to_vec(), depth, text: t, refs: segment_refs(&c, &unit_id), masked: mk, kinds: kinds.to_vec() });
            }
        }
    }
    // a unit with no heading starts its first line with its number: "(1) for sample filers ..."
    if depth > 0 && heading.is_empty() && atoms.len() > 1 && atoms[0].path == path && atoms[1].path == path && atoms[0].refs.is_empty() {
        let second = atoms.remove(1);
        let first = &mut atoms[0];
        first.text = format!("{} {}", first.text, second.text);
        first.masked = format!("{} {}", first.masked, second.masked);
        first.refs = second.refs;
    }
    atoms
}

fn render(atoms: &[Atom]) -> String {
    atoms.iter().map(|a| format!("{}{}", "  ".repeat(a.depth.saturating_sub(1)), a.text)).collect::<Vec<_>>().join("\n")
}

fn size(atoms: &[Atom]) -> usize {
    atoms.iter().map(|a| chars(&a.text) + 1 + 2 * a.depth.saturating_sub(1)).sum()
}

/// Split after ".", ";" or ":" followed by whitespace.
fn sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut prev: Option<char> = None;
    let mut it = text.chars().peekable();
    while let Some(c) = it.next() {
        if is_space(c) && matches!(prev, Some('.' | ';' | ':')) {
            out.push(std::mem::take(&mut cur));
            while it.peek().is_some_and(|&n| is_space(n)) {
                it.next();
            }
            prev = None;
            continue;
        }
        cur.push(c);
        prev = Some(c);
    }
    out.push(cur);
    out
}

fn take_chars(s: &str, n: usize) -> (String, String) {
    match s.char_indices().nth(n) {
        Some((i, _)) => (s[..i].to_string(), s[i..].to_string()),
        None => (s.to_string(), String::new()),
    }
}

fn split_long_atom(a: &Atom, max_chars: usize) -> Vec<Vec<Atom>> {
    let mut pieces: Vec<String> = Vec::new();
    let mut cur = String::new();
    for mut s in sentences(&a.text) {
        while chars(&s) > max_chars {
            // pathological: no sentence breaks
            if !cur.is_empty() {
                pieces.push(std::mem::take(&mut cur));
            }
            let (head, rest) = take_chars(&s, max_chars);
            pieces.push(head);
            s = rest;
        }
        if !cur.is_empty() && chars(&cur) + 1 + chars(&s) > max_chars {
            pieces.push(std::mem::replace(&mut cur, s));
        } else {
            cur = format!("{cur} {s}").trim_matches(is_space).to_string();
        }
    }
    if !cur.is_empty() {
        pieces.push(cur);
    }
    let mut out: Vec<Vec<Atom>> = Vec::new();
    let mut remaining = a.refs.clone();
    for p in pieces {
        let mine: Vec<Ref> = remaining.iter().filter(|r| !r.ref_text.is_empty() && p.contains(&r.ref_text)).cloned().collect();
        remaining.retain(|r| !mine.contains(r));
        out.push(vec![Atom { path: a.path.clone(), depth: a.depth, text: p, refs: mine, masked: String::new(), kinds: a.kinds.clone() }]);
    }
    if !remaining.is_empty() {
        // refs whose text we could not place go with the first piece
        out[0][0].refs.extend(remaining);
    }
    out
}

/// Pack atoms into chunks no longer than max_chars, breaking at unit
/// boundaries: first between subsections, then paragraphs, and so on.
pub fn split_atoms(atoms: Vec<Atom>, max_chars: usize, level: usize) -> Vec<Vec<Atom>> {
    if size(&atoms) <= max_chars {
        return vec![atoms];
    }
    // group consecutive atoms by their unit at this level
    let mut groups: Vec<Vec<Atom>> = Vec::new();
    let mut key_prev: Option<String> = None;
    for a in atoms {
        let key = a.path.get(level).cloned();
        if !groups.is_empty() && key.is_some() && key == key_prev {
            groups.last_mut().unwrap().push(a);
        } else {
            groups.push(vec![a]);
        }
        key_prev = key;
    }
    if groups.len() == 1 {
        let g = groups.pop().unwrap();
        if g.len() == 1 {
            return split_long_atom(&g[0], max_chars);
        }
        if g.iter().all(|a| a.path.len() <= level + 1) {
            // no deeper structure: pack line by line
            groups = g.into_iter().map(|a| vec![a]).collect();
        } else {
            return split_atoms(g, max_chars, level + 1);
        }
    }
    let mut chunks: Vec<Vec<Atom>> = Vec::new();
    let mut cur: Vec<Atom> = Vec::new();
    for g in groups {
        if size(&g) > max_chars {
            if !cur.is_empty() {
                chunks.push(std::mem::take(&mut cur));
            }
            chunks.extend(split_atoms(g, max_chars, level + 1));
        } else if !cur.is_empty() && size(&cur) + size(&g) > max_chars {
            chunks.push(std::mem::replace(&mut cur, g));
        } else {
            cur.extend(g);
        }
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

// --------------------------------------------------------------------------
// Walk the hierarchy
// --------------------------------------------------------------------------
/// (element, kind, index of the enclosing unit) for units down to sections,
/// ignoring anything quoted inside notes or amendments.
fn walk_hierarchy<'a, 'i>(root: Node<'a, 'i>) -> Vec<(Node<'a, 'i>, String, Option<usize>)> {
    fn rec<'a, 'i>(el: Node<'a, 'i>, parent: Option<usize>, out: &mut Vec<(Node<'a, 'i>, String, Option<usize>)>) {
        for c in elements(&el) {
            let name = local(&c);
            if non_operative(name) || name == "quotedContent" {
                continue;
            }
            if HIERARCHY.contains(&name) || name == "section" {
                let i = out.len();
                out.push((c, name.to_string(), parent));
                if name != "section" {
                    rec(c, if attr(&c, "identifier").is_some() { Some(i) } else { parent }, out);
                }
            } else {
                rec(c, parent, out);
            }
        }
    }
    let mut out = Vec::new();
    rec(root, None, &mut out);
    out
}

/// Identifiers for every unit, made unique. The OLRC sometimes gives two units the
/// same identifier, e.g. a repealed chapter 38 and the current chapter 38 of
/// subtitle D. The current one keeps the plain identifier, since that is what
/// citations mean; the others get "~2", "~3" ... appended.
fn unit_identifiers(units: &[(Node, String, Option<usize>)]) -> (Vec<String>, Vec<(String, String)>) {
    let mut raw: Vec<String> = Vec::with_capacity(units.len());
    for (el, kind, parent) in units {
        let num = num_of(el);
        let id = attr(el, "identifier").unwrap_or_else(|| match parent {
            Some(p) => format!("{}/{kind}{num}", raw[*p]),
            None => format!("/{kind}{num}"),
        });
        raw.push(id);
    }
    let mut groups: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, id) in raw.iter().enumerate() {
        groups.entry(id.as_str()).or_default().push(i);
    }
    let mut ids = raw.clone();
    let mut renamed = Vec::new();
    for (id, idx) in groups.iter().filter(|(_, v)| v.len() > 1) {
        let keeper = idx.iter().copied().find(|&i| units[i].0.attribute("status").unwrap_or("").is_empty()).unwrap_or(idx[0]);
        let mut n = 1;
        for &i in idx.iter().filter(|&&i| i != keeper) {
            n += 1;
            ids[i] = format!("{id}~{n}");
            renamed.push((id.to_string(), ids[i].clone()));
        }
    }
    renamed.sort();
    (ids, renamed)
}

fn dump<T: Serialize>(path: &Path, rows: &[T]) -> Result<()> {
    let mut fh = BufWriter::new(fs::File::create(path).with_context(|| format!("writing {}", path.display()))?);
    for row in rows {
        serde_json::to_writer(&mut fh, row)?;
        fh.write_all(b"\n")?;
    }
    fh.flush()?;
    Ok(())
}

fn counter<'a>(it: impl Iterator<Item = &'a str>) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for k in it {
        *m.entry(k.to_string()).or_insert(0) += 1;
    }
    m
}

pub struct Parsed {
    pub provisions: Vec<Provision>,
    pub sections: Vec<Section>,
    pub chunks: Vec<Chunk>,
    pub refs: Vec<Ref>,
}

pub fn parse_str(xml: &str, max_chars: usize) -> Result<Parsed> {
    let doc = Document::parse_with_options(xml, ParsingOptions { allow_dtd: true, ..Default::default() })?;
    let units = walk_hierarchy(doc.root_element());

    let (ids, renamed) = unit_identifiers(&units);
    for (from, to) in &renamed {
        eprintln!("duplicate identifier {from}: also used by a repealed or later unit, renamed {to}");
    }
    let mut provisions = Vec::with_capacity(units.len());
    for (i, (el, kind, parent)) in units.iter().enumerate() {
        let num = num_of(el);
        let ident = ids[i].clone();
        let title_no = RE_TITLE_NO.captures(&ident).ok().flatten().map(|m| m[1].to_string());
        let t = title_no.as_deref().unwrap_or("None");
        let citation = if kind == "section" { format!("{t} U.S.C. \u{a7} {num}") } else { format!("{t} U.S.C. {kind} {num}").trim().to_string() };
        provisions.push(Provision {
            identifier: ident,
            kind: kind.clone(),
            num,
            heading: heading_of(el),
            parent: parent.map(|p| ids[p].clone()),
            status: el.attribute("status").unwrap_or("").to_string(),
            order: (i + 1) as u64,
            citation,
            title_number: title_no,
        });
    }

    let index = cite::Index::build(&provisions);
    let (mut sections, mut chunks, mut refs) = (Vec::new(), Vec::new(), Vec::new());
    for ((el, kind, _), prov) in units.iter().zip(provisions.iter()) {
        if kind != "section" {
            continue;
        }
        let ident = &prov.identifier;
        let mut atoms = body_atoms(el, &[], 0, &[]);
        for a in atoms.iter_mut() {
            if !a.masked.is_empty() {
                let ctx = cite::Context {
                    section_id: ident.clone(),
                    source_unit: a.path.last().cloned().unwrap_or_else(|| ident.clone()),
                    source_path: a.path.iter().map(|x| x.rsplit('/').next().unwrap_or(x).to_string()).collect(),
                    source_kinds: a.kinds.clone(),
                };
                let found = cite::extract(&a.masked, &ctx, &index);
                a.refs.extend(found);
            }
        }
        let text = render(&atoms);
        let sc = child(el, "sourceCredit");
        let header = format!("{}. {}", prov.citation, prov.heading).trim().to_string();

        let sec_chunks = if atoms.is_empty() { vec![] } else { split_atoms(atoms, max_chars, 0) };
        let n_chunks = sec_chunks.len();
        for (i, ch_atoms) in sec_chunks.into_iter().enumerate() {
            let cid = format!("{ident}#c{}", i + 1);
            let unit_of = |a: &Atom| a.path.first().cloned().unwrap_or_else(|| ident.clone());
            let body = render(&ch_atoms);
            chunks.push(Chunk {
                identifier: cid.clone(),
                section: ident.clone(),
                ordinal: (i + 1) as u64,
                citation: prov.citation.clone(),
                context_header: header.clone(),
                start_unit: unit_of(&ch_atoms[0]),
                end_unit: unit_of(ch_atoms.last().unwrap()),
                char_count: chars(&body) as u64,
                text: body,
            });
            for a in ch_atoms {
                for mut r in a.refs {
                    r.citing = cid.clone();
                    r.citing_kind = "chunk".into();
                    refs.push(if r.method == "text" { r } else { with_target(r) });
                }
            }
        }

        // references inside notes: attribute them to the section itself
        for c in elements(el) {
            if matches!(local(&c), "notes" | "note" | "sourceCredit") {
                for mut r in collect_refs(&c, ident, "note") {
                    r.citing = ident.clone();
                    r.citing_kind = "section".into();
                    refs.push(with_target(r));
                }
            }
        }

        sections.push(Section {
            identifier: ident.clone(),
            num: prov.num.clone(),
            heading: prov.heading.clone(),
            citation: prov.citation.clone(),
            status: prov.status.clone(),
            parent: prov.parent.clone(),
            char_count: chars(&text) as u64,
            text,
            source_credit: sc.map(|s| text_of(&s)).unwrap_or_default(),
            chunk_count: n_chunks as u64,
        });
    }

    let known: HashSet<&str> = provisions.iter().map(|p| p.identifier.as_str()).collect();
    let chunk_section: HashMap<&str, &str> = chunks.iter().map(|c| (c.identifier.as_str(), c.section.as_str())).collect();
    for r in refs.iter_mut() {
        r.resolved_in_corpus = known.contains(r.target_id.as_str());
        if r.scope.is_none() {
            let scope = if r.target_kind != "usc" {
                "external"
            } else if r.target_title.as_deref() != Some("26") {
                "other-title"
            } else if chunk_section.get(r.citing.as_str()).copied().unwrap_or(&r.citing) == r.target_id {
                "same-section"
            } else {
                "title-26"
            };
            r.scope = Some(scope.into());
        }
    }
    Ok(Parsed { provisions, sections, chunks, refs })
}

pub fn parse(xml_path: &Path, out_dir: &Path, max_chars: usize) -> Result<Value> {
    let xml = fs::read_to_string(xml_path).with_context(|| format!("reading {}", xml_path.display()))?;
    let p = parse_str(&xml, max_chars)?;
    fs::create_dir_all(out_dir)?;
    dump(&out_dir.join("provisions.jsonl"), &p.provisions)?;
    dump(&out_dir.join("sections.jsonl"), &p.sections)?;
    dump(&out_dir.join("chunks.jsonl"), &p.chunks)?;
    dump(&out_dir.join("references.jsonl"), &p.refs)?;
    let stats = stats(&p, xml_path, max_chars);
    fs::write(out_dir.join("stats.json"), serde_json::to_string_pretty(&stats)? + "\n")?;
    Ok(stats)
}

pub fn stats(p: &Parsed, xml_path: &Path, max_chars: usize) -> Value {
    let chunk_section: HashMap<&str, &str> = p.chunks.iter().map(|c| (c.identifier.as_str(), c.section.as_str())).collect();
    let text_refs: Vec<&Ref> = p.refs.iter().filter(|r| r.context == "text").collect();
    let s2s: HashSet<(&str, &str)> = text_refs
        .iter()
        .filter(|r| r.target_type == "section" && r.scope.as_deref() != Some("same-section"))
        .map(|r| (chunk_section[r.citing.as_str()], r.target_id.as_str()))
        .collect();
    let in_t26: Vec<&(&str, &str)> = s2s.iter().filter(|(_, b)| b.starts_with("/us/usc/t26/")).collect();
    let mut cited: Vec<(String, u64)> = counter(in_t26.iter().map(|(_, t)| *t)).into_iter().collect();
    cited.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    let scope = |r: &&Ref| r.scope.clone().unwrap_or_default();
    let text_scopes: Vec<String> = text_refs.iter().map(scope).collect();
    json!({
        "source_file": xml_path.file_name().map(|f| f.to_string_lossy().to_string()),
        "max_chunk_chars": max_chars,
        "provisions_by_kind": counter(p.provisions.iter().map(|x| x.kind.as_str())),
        "sections": p.sections.len(),
        "sections_by_status": counter(p.sections.iter().map(|s| if s.status.is_empty() { "current" } else { s.status.as_str() })),
        "chunks": p.chunks.len(),
        "references_total": p.refs.len(),
        "references_in_text": text_refs.len(),
        "references_in_notes": p.refs.len() - text_refs.len(),
        "text_references_by_method": counter(text_refs.iter().map(|r| r.method.as_str())),
        "text_references_by_scope": counter(text_scopes.iter().map(String::as_str)),
        "text_references_by_target_kind": counter(text_refs.iter().map(|r| r.target_kind.as_str())),
        "text_references_unresolved_in_title_26": text_refs.iter().filter(|r| r.target_title.as_deref() == Some("26") && !r.resolved_in_corpus).count(),
        "distinct_section_to_section_links": s2s.len(),
        "distinct_section_to_section_links_within_title_26": in_t26.len(),
        "most_cited_title_26_sections": cited.iter().take(25).map(|(t, n)| json!({"section": t, "citing_sections": n})).collect::<Vec<_>>(),
    })
}
