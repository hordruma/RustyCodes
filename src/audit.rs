//! Audit layer: extra facts for finding drafting flaws in Title 26.
//!
//! `usc-kg audit` reads the same USLM XML as `parse` and writes, next to the parse output:
//!
//!   units.jsonl        every subdivision below the section (subsection, paragraph, ...),
//!                      with its status (e.g. "repealed") and whether its designation is
//!                      used twice in the same place
//!   flags.jsonl        the OLRC's own editorial flags: "So in original" footnotes (errors
//!                      in the enacted text) and "References in Text" notes that say a cited
//!                      provision was repealed, redesignated or "probably" means something else
//!   definitions.jsonl  defined terms ("the term “X” means ..."), with the scope phrase that
//!                      governs them ("For purposes of this chapter") and, for definitions by
//!                      reference ("has the meaning given such term by section 7701(a)(1)"),
//!                      the provision the meaning is borrowed from
//!   sunsets.jsonl      termination clauses ("shall not apply to taxable years beginning after
//!                      December 31, 2025") with their date
//!
//! None of this decides what is a flaw. The facts are loaded into TypeDB and the
//! questions are asked there (see queries/audit.tql).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::Path;
use std::sync::LazyLock;

use anyhow::Result;
use fancy_regex::Regex;
use roxmltree::{Document, Node, NodeId, ParsingOptions};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::parse::{attr, elements, local, non_operative, norm, num_of, SUBDIVISIONS};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Unit {
    pub identifier: String,
    pub kind: String,
    pub num: String,
    pub heading: String,
    pub parent: String,
    pub section: String,
    pub status: String,
    /// true when another unit in the same place already has this designation
    pub duplicate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Flag {
    pub identifier: String,
    /// "footnote" (So in original) or "references-in-text"
    pub source: String,
    pub category: String,
    pub text: String,
    /// words of the statute just before the footnote mark, or the note paragraph itself
    pub context: String,
    /// nearest unit with an identifier (section, subdivision, or a unit above the section)
    pub location: String,
    pub section: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Definition {
    pub identifier: String,
    pub term: String,
    /// means, includes, meaning-given
    pub form: String,
    pub unit: String,
    pub section: String,
    /// title, subtitle, chapter, subchapter, part, subpart, section, subsection, paragraph, ..., or unstated
    pub scope_kind: String,
    pub scope_phrase: String,
    pub text: String,
    /// for meaning-given: what the meaning is borrowed from
    pub lender_href: Option<String>,
    pub lender_section: Option<String>,
    /// title-26, other-title, other-act, unresolved
    pub lender_scope: Option<String>,
    pub lender_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sunset {
    pub identifier: String,
    pub unit: String,
    pub section: String,
    pub heading: String,
    pub date: String,
    pub year: i64,
    pub text: String,
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap_or_else(|e| panic!("bad regex {p}: {e}"))
}

static RE_SCOPE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:for (?:the )?purposes? of|as used in|when used in|in|under) this (title|subtitle|chapter|subchapter|part|subpart|section|subsection|paragraph|subparagraph|clause|subclause)\b")
});
static RE_TERM: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\bterms?\s+((?:\u201c[^\u201d]{1,100}\u201d(?:\s*(?:,\s*(?:and|or)?|and|or)\s*)?)+)\s*(?:\([^()]{0,160}\)\s*)?(?:shall\s+)?(means?|includes?|ha(?:s|ve)\s+the\s+(?:same\s+)?meanings?)\b")
});
static RE_QUOTED: LazyLock<Regex> = LazyLock::new(|| re(r"\u201c([^\u201d]{1,100})\u201d"));
static RE_LENDER: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^[^.;]{0,140}?\b(?:by|in|under|for purposes of)\s+(?:(section)\s+(\d+[A-Za-z]{0,3}(?:[-\u2013]\d+[A-Za-z]?)?)((?:\([A-Za-z0-9]{1,6}\))*)|(subsection)\s+\(([a-z]{1,3})\)((?:\([A-Za-z0-9]{1,6}\))*)|(paragraph)\s+\((\d{1,3}[A-Z]?)\)((?:\([A-Za-z0-9]{1,6}\))*))")
});
static RE_AFTER_CITE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^\s*(?:,\s*)?of\s+(?:(this title|the Internal Revenue Code of 1986)|title\s+(\d+)|(?:the\s+)?([A-Z][^,;.]{2,80}?Act[^,;.]{0,30}))"));
static RE_PIN: LazyLock<Regex> = LazyLock::new(|| re(r"\(([A-Za-z0-9]{1,6})\)"));
static RE_SUNSET: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)\b(?:shall not apply|shall cease to apply|shall not be allowed|shall terminate|terminates?|expires?)\b[^.;]{0,200}?\b(?:after|on or after|beginning after|ending after)\s+((?:January|February|March|April|May|June|July|August|September|October|November|December)\s+\d{1,2},\s+(\d{4}))")
});
static RE_FN_CATEGORY: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("nonexistent-provision", re(r"(?i)no (?:section|subsec\.|subsection|par\.|subpar\.|cl\.|clause)[^.]* has been enacted|there is no (?:section|subsec|par|subpar|cl)|does not contain")),
        ("duplicate-designation", re(r"(?i)\btwo (?:sections|subsecs|pars|subpars|cls|clauses)\b|there are two\b")),
        ("wrong-cross-reference", re(r"(?i)probably should (?:be|refer to|read)[^.]*(?:section|subsec|subsection|paragraph|subparagraph|par\.|\(\w{1,4}\)|\d{3,})")),
        ("ambiguous-reference", re(r"(?i)probably means")),
        ("heading-mismatch", re(r"(?i)catchline")),
        ("punctuation", re(r"(?i)comma|period|semicolon|parenthes|colon|hyphen|quotation|dash|capitaliz")),
        ("wording", re(r"(?i)probably should|should not appear|word")),
    ]
});
static RE_RIT_KEY: LazyLock<Regex> =
    LazyLock::new(|| re(r"(?i)\b(was repealed|were repealed|redesignated|renumbered|was struck|was omitted|no longer|terminated|probably (?:means|should))"));

/// Text of an element, leaving out notes and footnote markers.
fn clean_text(n: &Node) -> String {
    fn walk(n: &Node, out: &mut String) {
        for c in n.children() {
            if c.is_text() {
                out.push_str(c.text().unwrap_or(""));
            } else if c.is_element() {
                let name = local(&c);
                if non_operative(name) {
                    continue;
                }
                if name == "ref" && (c.attribute("class").unwrap_or("").contains("footnoteRef") || c.attribute("idref").is_some()) {
                    continue;
                }
                walk(&c, out);
            }
        }
    }
    let mut s = String::new();
    walk(n, &mut s);
    norm(&s)
}

/// (lead, tail): text of a unit's own chapeau/content before its first subdivision, and
/// of its continuation after them. Headings and numbers are left out.
fn own_text(el: &Node) -> (String, String) {
    let (mut lead, mut tail) = (Vec::new(), Vec::new());
    let mut seen_sub = false;
    for c in elements(el) {
        let name = local(&c);
        if name == "num" || name == "heading" || non_operative(name) {
            continue;
        }
        if SUBDIVISIONS.contains(&name) {
            seen_sub = true;
            continue;
        }
        let t = clean_text(&c);
        if t.is_empty() {
            continue;
        }
        if seen_sub { tail.push(t) } else { lead.push(t) }
    }
    (lead.join(" "), tail.join(" "))
}

fn heading(el: &Node) -> String {
    crate::parse::heading_of(el)
}

struct Walk<'a, 'i> {
    units: Vec<Unit>,
    /// (unit element, index in units) for definition and sunset scans
    els: Vec<(Node<'a, 'i>, usize)>,
    /// section id -> section element
    sections: Vec<(Node<'a, 'i>, String)>,
}

fn walk_units<'a, 'i>(root: Node<'a, 'i>) -> Walk<'a, 'i> {
    let mut w = Walk { units: vec![], els: vec![], sections: vec![] };
    fn sub<'a, 'i>(el: Node<'a, 'i>, parent: &str, section: &str, w: &mut Walk<'a, 'i>, seen: &mut HashSet<String>) {
        for c in elements(&el) {
            let name = local(&c);
            if non_operative(name) || name == "quotedContent" {
                continue;
            }
            if SUBDIVISIONS.contains(&name) {
                let num = num_of(&c);
                let raw = attr(&c, "identifier").unwrap_or_else(|| format!("{parent}/{num}"));
                let mut id = raw.clone();
                let duplicate = !seen.insert(raw.clone());
                if duplicate {
                    let mut n = 2;
                    while seen.contains(&format!("{raw}~{n}")) {
                        n += 1;
                    }
                    id = format!("{raw}~{n}");
                    seen.insert(id.clone());
                }
                let i = w.units.len();
                w.units.push(Unit {
                    identifier: id.clone(),
                    kind: name.to_string(),
                    num,
                    heading: heading(&c),
                    parent: parent.to_string(),
                    section: section.to_string(),
                    status: c.attribute("status").unwrap_or("").to_string(),
                    duplicate,
                });
                w.els.push((c, i));
                sub(c, &id, section, w, seen);
            } else {
                sub(c, parent, section, w, seen);
            }
        }
    }
    fn top<'a, 'i>(el: Node<'a, 'i>, w: &mut Walk<'a, 'i>, seen: &mut HashSet<String>) {
        for c in elements(&el) {
            let name = local(&c);
            if non_operative(name) || name == "quotedContent" {
                continue;
            }
            if name == "section" {
                if let Some(id) = attr(&c, "identifier") {
                    w.sections.push((c, id.clone()));
                    sub(c, &id, &id, w, seen);
                }
            } else {
                top(c, w, seen);
            }
        }
    }
    let mut seen = HashSet::new();
    top(root, &mut w, &mut seen);
    w
}

/// Nearest ancestor (or self) with an identifier, and the enclosing section's identifier.
fn locate(n: &Node) -> (String, String) {
    let mut location = String::new();
    let mut section = String::new();
    for a in n.ancestors() {
        if !a.is_element() {
            continue;
        }
        if location.is_empty() {
            if let Some(id) = attr(&a, "identifier") {
                location = id;
            }
        }
        if local(&a) == "section" {
            if let Some(id) = attr(&a, "identifier") {
                section = id;
                break;
            }
        }
    }
    (location, section)
}

/// Statute words just before a footnote mark (up to `max` characters).
fn words_before(container: &Node, mark: NodeId, max: usize) -> String {
    let mut out = String::new();
    'outer: for d in container.descendants() {
        if d.id() == mark {
            break;
        }
        if d.is_text() {
            for a in d.ancestors().skip(1) {
                if a.id() == container.id() {
                    break;
                }
                if a.is_element() && non_operative(local(&a)) {
                    continue 'outer;
                }
            }
            out.push_str(d.text().unwrap_or(""));
        }
    }
    let t = norm(&out);
    let n = t.chars().count();
    t.chars().skip(n.saturating_sub(max)).collect()
}

fn flags(doc: &Document) -> Vec<Flag> {
    let mut out = Vec::new();
    // 1. "So in original" footnotes
    let mut fn_index: HashMap<String, NodeId> = HashMap::new();
    for d in doc.descendants().filter(|d| d.is_element() && local(d) == "ref") {
        if let Some(idref) = d.attribute("idref") {
            fn_index.entry(idref.to_string()).or_insert(d.id());
        }
    }
    for n in doc.descendants().filter(|d| d.is_element() && local(d) == "note" && d.attribute("type") == Some("footnote")) {
        let text = norm(&crate::parse::raw_text(&n));
        let text = text.trim_start_matches(|c: char| c.is_ascii_digit() || c == ' ').to_string();
        if !text.contains("So in original") {
            continue;
        }
        let (location, section) = locate(&n);
        let category = RE_FN_CATEGORY
            .iter()
            .find(|(_, r)| r.is_match(&text).unwrap_or(false))
            .map(|(c, _)| c.to_string())
            .unwrap_or_else(|| "unexplained".to_string());
        let context = match (n.attribute("id").and_then(|id| fn_index.get(id)), n.parent_element()) {
            (Some(&mark), Some(p)) => {
                // climb to a container big enough to hold some words
                let mut c = p;
                while clean_text(&c).chars().count() < 60 {
                    match c.parent_element() {
                        Some(x) if local(&x) != "section" => c = x,
                        _ => break,
                    }
                }
                words_before(&c, mark, 220)
            }
            _ => String::new(),
        };
        out.push(Flag {
            identifier: format!("flag:{}", n.attribute("id").unwrap_or("")),
            source: "footnote".into(),
            category,
            text,
            context,
            location,
            section,
        });
    }
    // 2. "References in Text" notes that report a cited provision repealed, redesignated, etc.
    let mut k = 0usize;
    for n in doc.descendants().filter(|d| d.is_element() && local(d) == "note" && d.attribute("topic") == Some("referencesInText")) {
        let (location, section) = locate(&n);
        for p in elements(&n).filter(|c| local(c) == "p") {
            let text = norm(&crate::parse::raw_text(&p));
            if let Ok(Some(m)) = RE_RIT_KEY.find(&text) {
                k += 1;
                let key = m.as_str().to_lowercase();
                let category = if key.contains("redesignated") || key.contains("renumbered") {
                    "cited-provision-redesignated"
                } else if key.contains("probably") {
                    "cited-provision-probably-means"
                } else if key.contains("repealed") || key.contains("struck") || key.contains("omitted") || key.contains("terminated") {
                    "cited-provision-repealed"
                } else {
                    "cited-provision-other"
                };
                out.push(Flag {
                    identifier: format!("rit:{k}"),
                    source: "references-in-text".into(),
                    category: category.into(),
                    text: text.chars().take(1500).collect(),
                    context: String::new(),
                    location: location.clone(),
                    section: section.clone(),
                });
            }
        }
    }
    out
}

/// Scope phrase governing a definition: the last one before the term in the unit's own
/// words, else the nearest one in an enclosing unit's lead-in, else in the section's.
fn scope_for(lead_before: &str, el: &Node) -> (String, String) {
    let last = |s: &str| -> Option<(String, String)> {
        let mut found = None;
        for m in RE_SCOPE.captures_iter(s).flatten() {
            found = Some((m[1].to_lowercase(), m[0].to_string()));
        }
        found
    };
    if let Some(x) = last(lead_before) {
        return x;
    }
    let mut cur = el.parent_element();
    while let Some(p) = cur {
        let name = local(&p);
        if SUBDIVISIONS.contains(&name) || name == "section" {
            let (lead, _) = own_text(&p);
            if let Some(x) = last(&lead) {
                return x;
            }
            if name == "section" {
                break;
            }
        }
        cur = p.parent_element();
    }
    ("unstated".into(), String::new())
}

fn subsection_of(unit: &str, section: &str) -> Option<String> {
    let rest = unit.strip_prefix(section)?.trim_start_matches('/');
    let first = rest.split('/').next().filter(|s| !s.is_empty())?;
    Some(format!("{section}/{first}"))
}

fn pin_path(pins: &str) -> String {
    RE_PIN.captures_iter(pins).flatten().map(|m| format!("/{}", &m[1])).collect()
}

fn definitions(w: &Walk) -> Vec<Definition> {
    let mut out = Vec::new();
    let mut scan = |el: &Node, unit: &str, section: &str| {
        let (lead, tail) = own_text(el);
        for text in [&lead, &tail] {
            if !text.contains('\u{201c}') {
                continue;
            }
            for m in RE_TERM.captures_iter(text).flatten() {
                let whole = m.get(0).unwrap();
                let verb = m[2].to_lowercase();
                let form = if verb.starts_with("mean") {
                    "means"
                } else if verb.starts_with("include") {
                    "includes"
                } else {
                    "meaning-given"
                };
                let (scope_kind, scope_phrase) = scope_for(&text[..whole.start()], el);
                let after: String = text[whole.end()..].chars().take(260).collect();
                let (mut lender_href, mut lender_section, mut lender_scope, mut lender_text) = (None, None, None, None);
                if form == "meaning-given" {
                    lender_scope = Some("unresolved".to_string());
                    if let Ok(Some(c)) = RE_LENDER.captures(&after) {
                        let cite_end = c.get(0).unwrap().end();
                        let following = &after[cite_end..];
                        lender_text = Some(after[..cite_end].trim().to_string());
                        if c.get(1).is_some() {
                            let sec = format!("/us/usc/t26/s{}", c[2].replace('\u{2013}', "-"));
                            match RE_AFTER_CITE.captures(following).ok().flatten() {
                                Some(f) if f.get(1).is_some() => {
                                    lender_scope = Some("title-26".into());
                                }
                                Some(f) if f.get(2).is_some() => {
                                    lender_scope = Some("other-title".into());
                                    lender_text = Some(format!("{} of title {}", after[..cite_end].trim(), &f[2]));
                                }
                                Some(f) if f.get(3).is_some() => {
                                    lender_scope = Some("other-act".into());
                                    lender_text = Some(format!("{} of {}", after[..cite_end].trim(), f[3].trim()));
                                }
                                _ => lender_scope = Some("title-26".into()),
                            }
                            if lender_scope.as_deref() == Some("title-26") {
                                lender_href = Some(format!("{sec}{}", pin_path(&c[3])));
                                lender_section = Some(sec);
                            }
                        } else if c.get(4).is_some() {
                            lender_scope = Some("title-26".into());
                            lender_href = Some(format!("{section}/{}{}", &c[5], pin_path(&c[6])));
                            lender_section = Some(section.to_string());
                        } else if c.get(7).is_some() {
                            if let Some(ss) = subsection_of(unit, section) {
                                lender_scope = Some("title-26".into());
                                lender_href = Some(format!("{ss}/{}{}", &c[8], pin_path(&c[9])));
                                lender_section = Some(section.to_string());
                            }
                        }
                    }
                }
                let snippet: String = text[whole.start()..].chars().take(400).collect();
                for t in RE_QUOTED.captures_iter(&m[1]).flatten() {
                    let term = t[1].trim().trim_end_matches(',').to_lowercase();
                    out.push(Definition {
                        identifier: format!("def:{}:{}", unit, out.len() + 1),
                        term,
                        form: form.into(),
                        unit: unit.to_string(),
                        section: section.to_string(),
                        scope_kind: scope_kind.clone(),
                        scope_phrase: scope_phrase.clone(),
                        text: snippet.clone(),
                        lender_href: lender_href.clone(),
                        lender_section: lender_section.clone(),
                        lender_scope: lender_scope.clone(),
                        lender_text: lender_text.clone(),
                    });
                }
            }
        }
    };
    for (el, id) in &w.sections {
        scan(el, id, id);
    }
    for (el, i) in &w.els {
        let u = &w.units[*i];
        scan(el, &u.identifier, &u.section);
    }
    out
}

fn sunsets(w: &Walk) -> Vec<Sunset> {
    let mut out = Vec::new();
    let mut scan = |el: &Node, unit: &str, section: &str, head: &str| {
        let (lead, tail) = own_text(el);
        for text in [&lead, &tail] {
            for m in RE_SUNSET.captures_iter(text).flatten() {
                let year: i64 = m[2].parse().unwrap_or(0);
                out.push(Sunset {
                    identifier: format!("sunset:{}:{}", unit, out.len() + 1),
                    unit: unit.to_string(),
                    section: section.to_string(),
                    heading: head.to_string(),
                    date: m[1].to_string(),
                    year,
                    text: m[0].chars().take(400).collect(),
                });
            }
        }
    };
    for (el, id) in &w.sections {
        scan(el, id, id, &heading(el));
    }
    for (el, i) in &w.els {
        let u = &w.units[*i];
        scan(el, &u.identifier, &u.section, &u.heading);
    }
    out
}

fn dump<T: Serialize>(path: &Path, rows: &[T]) -> Result<()> {
    let mut s = String::new();
    for r in rows {
        s.push_str(&serde_json::to_string(r)?);
        s.push('\n');
    }
    fs::write(path, s)?;
    Ok(())
}

fn count<'a>(it: impl Iterator<Item = &'a str>) -> BTreeMap<String, u64> {
    let mut m = BTreeMap::new();
    for k in it {
        *m.entry(k.to_string()).or_insert(0) += 1;
    }
    m
}

pub fn run(xml_path: &Path, out: &Path) -> Result<Value> {
    let xml = fs::read_to_string(xml_path)?;
    let doc = Document::parse_with_options(&xml, ParsingOptions { allow_dtd: true, ..Default::default() })?;
    let w = walk_units(doc.root_element());
    let fl = flags(&doc);
    let defs = definitions(&w);
    let suns = sunsets(&w);
    fs::create_dir_all(out)?;
    dump(&out.join("units.jsonl"), &w.units)?;
    dump(&out.join("flags.jsonl"), &fl)?;
    dump(&out.join("definitions.jsonl"), &defs)?;
    dump(&out.join("sunsets.jsonl"), &suns)?;
    let mut unit_ids: HashSet<String> = w.units.iter().map(|u| u.identifier.clone()).collect();
    unit_ids.extend(w.sections.iter().map(|(_, id)| id.clone()));
    let tm = crate::temporal::extract(&doc, &unit_ids);
    dump(&out.join("laws.jsonl"), &tm.laws)?;
    dump(&out.join("amendments.jsonl"), &tm.amendments)?;
    dump(&out.join("timings.jsonl"), &tm.timings)?;
    dump(&out.join("taking-effect.jsonl"), &tm.taking_effect)?;
    let stats = json!({
        "units": w.units.len(),
        "units_by_kind": count(w.units.iter().map(|u| u.kind.as_str())),
        "units_by_status": count(w.units.iter().map(|u| if u.status.is_empty() { "current" } else { u.status.as_str() })),
        "duplicate_designations": w.units.iter().filter(|u| u.duplicate).count(),
        "flags_by_category": count(fl.iter().map(|f| f.category.as_str())),
        "definitions": defs.len(),
        "definitions_by_form": count(defs.iter().map(|d| d.form.as_str())),
        "definitions_by_scope": count(defs.iter().map(|d| d.scope_kind.as_str())),
        "borrowed_by_lender_scope": count(defs.iter().filter_map(|d| d.lender_scope.as_deref())),
        "sunsets": suns.len(),
        "laws": tm.laws.len(),
        "laws_with_enactment_date": tm.laws.iter().filter(|l| l.enacted.is_some()).count(),
        "amendments": tm.amendments.len(),
        "amendments_by_action": count(tm.amendments.iter().map(|a| a.action.as_str())),
        "amendments_resolved_below_section": tm.amendments.iter().filter(|a| a.target != a.section).count(),
        "timings": tm.timings.len(),
        "timings_by_origin": count(tm.timings.iter().map(|t| t.origin.as_str())),
        "timings_by_trigger": count(tm.timings.iter().map(|t| t.trigger.as_str())),
        "taking_effect_pairs": tm.taking_effect.len(),
        "amendments_with_a_timing": tm.taking_effect.iter().map(|x| x.amendment.as_str()).collect::<HashSet<_>>().len(),
    });
    fs::write(out.join("audit-stats.json"), serde_json::to_string_pretty(&stats)?)?;
    Ok(stats)
}
