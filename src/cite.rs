//! Find citations written as plain text in Title 26.
//!
//! The OLRC marks up citations to other laws as `<ref href=...>` links, but nearly all
//! of Title 26's references to itself ("section 401(k)(2)", "this chapter",
//! "subparagraph (B)") are plain text. This module finds those and resolves them to
//! USLM identifiers.
//!
//! What it recognizes:
//!   section 401(k)(2) / sections 401(a), 403(a), and 408 / sections 56 through 59
//!   ... of this title / of the Internal Revenue Code of 1986   -> Title 26
//!   ... of title 31                                             -> another title
//!   ... of the Social Security Act (or any other act)           -> skipped
//!   subsection (b) of section 501 / paragraph (2) of subsection (b)
//!   subsection (b), paragraph (2) ...                           -> same section
//!   chapter 1 / subchapter A of chapter 1 / part II / this chapter

use std::collections::HashMap;
use std::sync::LazyLock;

use fancy_regex::Regex;

use crate::model::{Provision, Ref};

/// Stands in for text already inside a `<ref href>` link.
pub const MASK: &str = "\u{27e6}R\u{27e7}";

const HIER_KINDS: [&str; 5] = ["subtitle", "chapter", "subchapter", "part", "subpart"];

pub fn sub_level(kind: &str) -> u32 {
    match kind {
        "subsection" => 1,
        "paragraph" => 2,
        "subparagraph" => 3,
        "clause" => 4,
        "subclause" => 5,
        "item" => 6,
        "subitem" => 7,
        "subsubitem" => 8,
        _ => 99,
    }
}

const SEC_NUM: &str = r"\d+[A-Za-z]{0,3}(?:[-\x{2013}]\d+[A-Za-z]?)?(?!\d)(?!\.\d)";
const PIN: &str = r"(?:\([A-Za-z0-9]{1,6}\))*";
const LIST_SEP: &str = r"(?:,\s*(?:and\s+|or\s+)?|\s+(?:and|or|and/or)\s+|\s+through\s+)";
const SUB_KIND: &str = r"(?:subsection|paragraph|subparagraph|clause|subclause|item|subitem|subsubitem)";
const HIER_NUM: &str = r"(?:\d+[A-Z]?|[A-Z]{1,4})";
/// e.g. "(as the case may be)" before "of ..."
const PAREN: &str = r"(?:\s*\([^()]{0,60}\))?";

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap_or_else(|e| panic!("bad regex {p}: {e}"))
}

fn sub_one() -> String {
    format!(r"{SUB_KIND}\s+\([A-Za-z0-9]{{1,6}}\){PIN}")
}

static RE_SECTION: LazyLock<Regex> = LazyLock::new(|| {
    let sec_item = format!("{SEC_NUM}{PIN}");
    let sec_list = format!("{sec_item}(?:{LIST_SEP}{sec_item})*");
    re(&format!(r"\b(?P<chain>(?:{}\s+of\s+)*)[Ss]ections?\s+(?P<list>{sec_list})", sub_one()))
});
static RE_SEC_ITEM: LazyLock<Regex> = LazyLock::new(|| re(&format!("({SEC_NUM})({PIN})")));
static RE_SUB_OF_THIS: LazyLock<Regex> = LazyLock::new(|| {
    let s = sub_one();
    re(&format!(r"\b(?P<chain>(?:{s}\s+of\s+)*{s})\s+of\s+this\s+section\b"))
});
static RE_SUB_CHAIN: LazyLock<Regex> = LazyLock::new(|| {
    let s = sub_one();
    re(&format!(r"\b(?P<chain>{s}(?:\s+of\s+{s})*)"))
});
static RE_SUB_PLURAL: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"\b(subsection|paragraph|subparagraph|clause|subclause|item|subitem)s?\s+(\([A-Za-z0-9]{{1,6}}\){PIN}(?:{LIST_SEP}\([A-Za-z0-9]{{1,6}}\){PIN})+)"
    ))
});
static RE_PIN_ITEM: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"\([A-Za-z0-9]{{1,6}}\){PIN}")));
static RE_HIER: LazyLock<Regex> = LazyLock::new(|| {
    let one = format!(r"(?:[Ss]ubtitle|[Cc]hapter|[Ss]ubchapter|[Pp]art|[Ss]ubpart)\s+{HIER_NUM}\b");
    re(&format!(r"\b(?P<chain>{one}(?:\s+of\s+{one})*)"))
});
static RE_HIER_UNIT: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"(?i)(subtitle|chapter|subchapter|part|subpart)\s+({HIER_NUM})\b")));
static RE_THIS_HIER: LazyLock<Regex> = LazyLock::new(|| re(r"\bthis\s+(subtitle|chapter|subchapter|part|subpart)\b"));
static RE_CHAIN_UNIT: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"({SUB_KIND})\s+((?:\([A-Za-z0-9]{{1,6}}\))+)")));
static RE_PAREN_PART: LazyLock<Regex> = LazyLock::new(|| re(r"\(([^)]+)\)"));
static RE_CONJ: LazyLock<Regex> = LazyLock::new(|| re(r"\b(and|or|through)\b"));

static RE_TAIL_T26: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(r"^{PAREN}\s+of\s+(?:this\s+title|the\s+Internal\s+Revenue\s+Code\s+of\s+1986)\b"))
});
static RE_TAIL_CFR: LazyLock<Regex> =
    LazyLock::new(|| re(&format!(r"^{PAREN}\s+of\s+title\s+\d+,?\s+Code\s+of\s+Federal\s+Regulations")));
static RE_TAIL_TITLE: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^{PAREN}\s+of\s+title\s+(\d+)\b")));
/// Any other "of ..." names another law.
static RE_TAIL_OTHER: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^{PAREN}\s+of\s+(?!this\s+title)\S")));

pub fn norm_num(n: &str) -> String {
    n.replace(['\u{2013}', '\u{2014}'], "-")
}

/// Up to `n` characters of `s` starting at byte `start`.
fn tail(s: &str, start: usize, n: usize) -> &str {
    let rest = &s[start..];
    match rest.char_indices().nth(n) {
        Some((i, _)) => &rest[..i],
        None => rest,
    }
}

fn is_match(r: &Regex, s: &str) -> bool {
    r.is_match(s).unwrap_or(false)
}

/// Lookups over the parsed Title 26 hierarchy.
#[derive(Default)]
pub struct Index {
    /// section number -> identifier
    pub sections: HashMap<String, String>,
    /// section identifiers in document order
    pub section_order: Vec<String>,
    section_pos: HashMap<String, usize>,
    /// (parent, kind, num) -> identifier
    children: HashMap<(String, String, String), String>,
    /// (kind, num) -> identifier, first seen
    top: HashMap<(String, String), String>,
    parent: HashMap<String, String>,
    status: HashMap<String, String>,
    pub kind: HashMap<String, String>,
}

impl Index {
    pub fn build(provisions: &[Provision]) -> Index {
        let mut ix = Index::default();
        for p in provisions {
            let num = norm_num(&p.num);
            ix.kind.insert(p.identifier.clone(), p.kind.clone());
            if let Some(par) = &p.parent {
                ix.parent.insert(p.identifier.clone(), par.clone());
                ix.children
                    .entry((par.clone(), p.kind.clone(), num.clone()))
                    .or_insert_with(|| p.identifier.clone());
            }
            // when two units share a number (a repealed chapter 38 and the current one),
            // a citation by number means the current one
            let current = p.status.is_empty();
            match ix.top.get(&(p.kind.clone(), num.clone())) {
                Some(prev) if !current || ix.status.get(prev).is_none_or(|s| s.is_empty()) => {}
                _ => {
                    ix.top.insert((p.kind.clone(), num.clone()), p.identifier.clone());
                }
            }
            ix.status.insert(p.identifier.clone(), p.status.clone());
            if p.kind == "section" && p.title_number.as_deref() == Some("26") {
                match ix.sections.get(&num) {
                    Some(prev) if !current || ix.status.get(prev).is_none_or(|s| s.is_empty()) => {}
                    _ => {
                        ix.sections.insert(num, p.identifier.clone());
                    }
                }
                ix.section_pos.entry(p.identifier.clone()).or_insert(ix.section_order.len());
                ix.section_order.push(p.identifier.clone());
            }
        }
        ix
    }

    /// Nearest ancestor of each kind.
    pub fn ancestors(&self, ident: &str) -> HashMap<String, String> {
        let mut out = HashMap::new();
        let mut cur = self.parent.get(ident);
        while let Some(c) = cur {
            let k = self.kind.get(c).cloned().unwrap_or_default();
            out.entry(k).or_insert_with(|| c.clone());
            cur = self.parent.get(c);
        }
        out
    }

    fn child(&self, parent: &str, kind: &str, num: &str) -> Option<&String> {
        self.children.get(&(parent.to_string(), kind.to_string(), num.to_string()))
    }
}

pub struct Context {
    pub section_id: String,
    pub source_unit: String,
    /// subdivision numbers from the section down
    pub source_path: Vec<String>,
    /// their element names
    pub source_kinds: Vec<String>,
}

type Unit = (String, Vec<String>);

fn paren_parts(s: &str) -> Vec<String> {
    RE_PAREN_PART
        .captures_iter(s)
        .filter_map(|c| c.ok())
        .map(|c| c[1].to_string())
        .collect()
}

/// "paragraph (2)(B) of subsection (b) of " -> [("subsection",["b"]), ("paragraph",["2","B"])]
fn pin_from_chain(chain: &str) -> Vec<Unit> {
    let mut units: Vec<Unit> = RE_CHAIN_UNIT
        .captures_iter(chain)
        .filter_map(|c| c.ok())
        .map(|c| (c[1].to_string(), paren_parts(&c[2])))
        .collect();
    units.reverse();
    units
}

fn pin_str(parts: &[String]) -> String {
    parts.iter().map(|p| format!("({p})")).collect()
}

fn flat(units: &[Unit]) -> Vec<String> {
    units.iter().flat_map(|(_, p)| p.iter().cloned()).collect()
}

/// Complete a pinpoint from where the citation sits: "paragraph (2)" written
/// inside subsection (b) means (b)(2).
fn relative_pin(units: &[Unit], ctx: &Context) -> String {
    if units.is_empty() {
        return String::new();
    }
    let top_level = sub_level(&units[0].0);
    let mut parts: Vec<String> = ctx
        .source_path
        .iter()
        .zip(ctx.source_kinds.iter())
        .filter(|(_, k)| sub_level(k) < top_level)
        .map(|(n, _)| n.clone())
        .collect();
    parts.extend(flat(units));
    pin_str(&parts)
}

fn target(ident: &str, title: &str, typ: &str, pin: &str, text: &str, ctx: &Context, scope: &str) -> Ref {
    let href = format!("{ident}{}", paren_parts(pin).iter().map(|p| format!("/{p}")).collect::<String>());
    Ref {
        href,
        ref_text: text.to_string(),
        source_unit: ctx.source_unit.clone(),
        context: "text".into(),
        method: "text".into(),
        scope: Some(scope.into()),
        target_kind: "usc".into(),
        target_id: ident.into(),
        target_type: typ.into(),
        target_title: Some(title.into()),
        pinpoint: pin.into(),
        ..Default::default()
    }
}

fn overlaps(span: (usize, usize), taken: &[(usize, usize)]) -> bool {
    taken.iter().any(|&(s, e)| span.0 < e && s < span.1)
}

pub fn extract(masked: &str, ctx: &Context, ix: &Index) -> Vec<Ref> {
    let mut out: Vec<Ref> = Vec::new();
    let mut taken: Vec<(usize, usize)> = Vec::new();

    // 1. section citations, with any "subsection (b) of" chain in front
    for m in RE_SECTION.captures_iter(masked).filter_map(|c| c.ok()) {
        let whole = m.get(0).unwrap();
        let lm = m.name("list").unwrap();
        let (lst, lst_start) = (lm.as_str(), lm.start());
        let mut items: Vec<(usize, usize, String, String)> = RE_SEC_ITEM
            .captures_iter(lst)
            .filter_map(|c| c.ok())
            .map(|c| {
                let g = c.get(0).unwrap();
                (g.start(), g.end(), c[1].to_string(), c[2].to_string())
            })
            .collect();
        if items.is_empty() {
            continue;
        }
        let seps: Vec<&str> = items.windows(2).map(|w| &lst[w[0].1..w[1].0]).collect();
        // "section 4101, 4 cents": keep comma-joined items only when a later
        // "and", "or" or "through" shows that this really is a list
        let last_conj = seps.iter().rposition(|sp| is_match(&RE_CONJ, sp));
        let mut keep = items.len();
        for i in 0..seps.len() {
            if last_conj.is_none_or(|lc| i > lc) {
                keep = i + 1;
                break;
            }
        }
        items.truncate(keep);
        let end = lst_start + items.last().unwrap().1;
        let tl = tail(masked, end, 160);
        let mut title = "26".to_string();
        let mut extra = 0usize;
        if let Ok(Some(t)) = RE_TAIL_T26.find(tl) {
            extra = t.end();
        } else if is_match(&RE_TAIL_CFR, tl) {
            taken.push((whole.start(), end));
            continue;
        } else if let Ok(Some(t)) = RE_TAIL_TITLE.captures(tl) {
            title = t[1].to_string();
            extra = t.get(0).unwrap().end();
        } else if is_match(&RE_TAIL_OTHER, tl) {
            taken.push((whole.start(), end)); // a section of some other Act: not ours
            continue;
        }
        let span = (whole.start(), end + extra);
        let text = &masked[span.0..span.1];
        if text.contains(MASK) {
            continue;
        }
        taken.push(span);
        let chain_units = pin_from_chain(m.name("chain").map(|c| c.as_str()).unwrap_or(""));
        let mut nums: Vec<(String, String)> = Vec::new();
        for (i, it) in items.iter().enumerate() {
            let (num, pin) = (norm_num(&it.2), it.3.clone());
            if i > 0 && seps[i - 1].contains("through") && title == "26" && !nums.is_empty() {
                let x = ix.sections.get(&nums.last().unwrap().0);
                let y = ix.sections.get(&num);
                if let (Some(x), Some(y)) = (x, y) {
                    let (ia, ib) = (ix.section_pos[x] as i64, ix.section_pos[y] as i64);
                    if 0 < ib - ia && ib - ia <= 200 {
                        for sid in &ix.section_order[(ia + 1) as usize..ib as usize] {
                            let n = sid.rsplit_once("/s").map(|(_, n)| n).unwrap_or(sid);
                            nums.push((n.to_string(), String::new()));
                        }
                    }
                }
            }
            nums.push((num, pin));
        }
        for (j, (num, pin)) in nums.iter().enumerate() {
            let mut pin = pin.clone();
            if j == 0 && !chain_units.is_empty() {
                pin.push_str(&pin_str(&flat(&chain_units)));
            }
            let (ident, scope) = if title == "26" {
                let ident = ix.sections.get(num).cloned().unwrap_or_else(|| format!("/us/usc/t26/s{num}"));
                let scope = if ident == ctx.section_id { "same-section" } else { "title-26" };
                (ident, scope)
            } else {
                (format!("/us/usc/t{title}/s{num}"), "other-title")
            };
            out.push(target(&ident, &title, "section", &pin, text, ctx, scope));
        }
    }

    // 2. "subsection (b) of this section"
    for m in RE_SUB_OF_THIS.captures_iter(masked).filter_map(|c| c.ok()) {
        let g = m.get(0).unwrap();
        let span = (g.start(), g.end());
        if overlaps(span, &taken) {
            continue;
        }
        taken.push(span);
        let units = pin_from_chain(&m["chain"]);
        out.push(target(&ctx.section_id, "26", "section", &relative_pin(&units, ctx), g.as_str(), ctx, "same-section"));
    }

    // 3. bare subdivision chains and plural lists inside the same section
    for m in RE_SUB_PLURAL.captures_iter(masked).filter_map(|c| c.ok()) {
        let g = m.get(0).unwrap();
        let span = (g.start(), g.end());
        if overlaps(span, &taken) {
            continue;
        }
        let tl = tail(masked, g.end(), 120);
        taken.push(span);
        if is_match(&RE_TAIL_OTHER, tl) {
            continue;
        }
        let kind = m[1].to_string();
        for p in RE_PIN_ITEM.find_iter(&m[2]).filter_map(|x| x.ok()) {
            let units = vec![(kind.clone(), paren_parts(p.as_str()))];
            let pin = relative_pin(&units, ctx);
            out.push(target(&ctx.section_id, "26", "section", &pin, g.as_str(), ctx, "same-section"));
        }
    }
    for m in RE_SUB_CHAIN.captures_iter(masked).filter_map(|c| c.ok()) {
        let g = m.get(0).unwrap();
        let span = (g.start(), g.end());
        if overlaps(span, &taken) {
            continue;
        }
        let tl = tail(masked, g.end(), 120);
        taken.push(span);
        // "paragraph (2) of such section", "... of the Social Security Act": not resolvable here
        if is_match(&RE_TAIL_OTHER, tl) || is_match(&RE_TAIL_T26, tl) {
            continue;
        }
        let units = pin_from_chain(&m["chain"]);
        out.push(target(&ctx.section_id, "26", "section", &relative_pin(&units, ctx), g.as_str(), ctx, "same-section"));
    }

    // 4. "this chapter", "this subchapter" ...
    let anc = ix.ancestors(&ctx.section_id);
    for m in RE_THIS_HIER.captures_iter(masked).filter_map(|c| c.ok()) {
        let g = m.get(0).unwrap();
        let span = (g.start(), g.end());
        if overlaps(span, &taken) {
            continue;
        }
        let kind = &m[1];
        if let Some(a) = anc.get(kind) {
            taken.push(span);
            out.push(target(a, "26", kind, "", g.as_str(), ctx, "title-26"));
        }
    }

    // 5. "chapter 1", "subchapter A of chapter 1", "part II" ...
    for m in RE_HIER.captures_iter(masked).filter_map(|c| c.ok()) {
        let g = m.get(0).unwrap();
        let span = (g.start(), g.end());
        if overlaps(span, &taken) {
            continue;
        }
        let tl = tail(masked, g.end(), 120);
        let mut units: Vec<(String, String)> = RE_HIER_UNIT
            .captures_iter(&m["chain"])
            .filter_map(|c| c.ok())
            .map(|c| (c[1].to_lowercase(), c[2].to_string()))
            .collect();
        units.reverse(); // outermost first
        let mut title = "26".to_string();
        let mut extra = 0usize;
        if let Ok(Some(t)) = RE_TAIL_T26.find(tl) {
            extra = t.end();
        } else if let Ok(Some(t)) = RE_TAIL_TITLE.captures(tl) {
            title = t[1].to_string();
            extra = t.get(0).unwrap().end();
        } else if is_match(&RE_TAIL_OTHER, tl) {
            taken.push(span);
            continue;
        }
        let text = &masked[g.start()..g.end() + extra];
        taken.push((g.start(), g.end() + extra));
        let (kind0, num0) = units[0].clone();
        if title != "26" {
            if units.len() == 1 && kind0 == "chapter" {
                let ident = format!("/us/usc/t{title}/ch{num0}");
                out.push(target(&ident, &title, "chapter", "", text, ctx, "other-title"));
            }
            continue;
        }
        // find the outermost unit: by number at top level, else within this section's ancestors
        let mut cur: Option<String> = None;
        if kind0 == "subtitle" || kind0 == "chapter" {
            cur = ix.top.get(&(kind0.clone(), num0.clone())).cloned();
        } else {
            let k0 = HIER_KINDS.iter().position(|k| *k == kind0).unwrap();
            let outer = k0 - 1;
            let mut order = vec![HIER_KINDS[outer]];
            order.extend(HIER_KINDS[..outer].iter().rev());
            for ok in order {
                if let Some(a) = anc.get(ok) {
                    cur = ix.child(a, &kind0, &num0).cloned();
                    if cur.is_some() {
                        break;
                    }
                }
            }
        }
        for (kind, num) in &units[1..] {
            match &cur {
                None => break,
                Some(c) => cur = ix.child(c, kind, num).cloned(),
            }
        }
        if let Some(c) = cur {
            let k = ix.kind[&c].clone();
            out.push(target(&c, "26", &k, "", text, ctx, "title-26"));
        }
    }
    out
}
