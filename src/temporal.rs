//! Temporal layer: when each piece of Title 26 applies.
//!
//! Called by `usc-kg audit`, which writes these files next to the parse output:
//!
//!   laws.jsonl        public laws named in source credits and notes, with the date each
//!                     was enacted (from the `<date date="...">` that follows it)
//!   amendments.jsonl  one row per law per line of a section's Amendments note: the year,
//!                     the subdivision changed ("Subsec. (b)(4)" -> /us/usc/t26/s1202/b/4),
//!                     the amending law and its section, and what was done (added, struck,
//!                     substituted, redesignated, ...)
//!   timings.jsonl     dated conditions: "taxable years beginning after December 31, 2025",
//!                     "property placed in service before January 1, 2026" and the like,
//!                     read from the operative text of every unit and from the Effective
//!                     Date, Effective Date of Amendment, Termination Date and Prospective
//!                     Amendment notes. Each has a trigger (what the date is measured by),
//!                     a bound (after, before, on-or-after, on-or-before) and an ISO date.
//!   taking-effect.jsonl  amendment -> timing pairs: an Effective Date of Amendment note
//!                     line joined to the amendments in the same section by the same law
//!                     (and, where the note names them, the same sections of that law)
//!
//! The dates are loaded as TypeDB `date` values, so the graph can be asked what applied
//! on a given day, which changes are still to come, and where a provision outlives the
//! one it relies on (see queries/temporal.tql).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::LazyLock;

use fancy_regex::Regex;
use roxmltree::{Document, Node};
use serde::{Deserialize, Serialize};

use crate::parse::{attr, local, norm, non_operative};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Law {
    /// /us/pl/119/21
    pub identifier: String,
    /// Pub. L. 119-21
    pub citation: String,
    pub congress: i64,
    pub number: i64,
    /// ISO date of enactment, when a source credit or note gives it
    pub enacted: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Amendment {
    pub identifier: String,
    pub section: String,
    pub year: Option<i64>,
    /// "Subsec. (b)(4)" as the note writes it; empty when the line is about the section
    pub target_text: String,
    /// the unit the line names (or the section)
    pub target: String,
    /// /us/pl/119/21
    pub law: String,
    /// "70431": the section of the amending law
    pub law_section: String,
    /// added, struck, substituted, inserted, redesignated, amended-generally, repealed, other
    pub action: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Timing {
    pub identifier: String,
    /// operative-text, effectiveDate, effectiveDateOfAmendment, terminationDate, prospectiveAmendment
    pub origin: String,
    /// the unit (operative text) or section (notes) the condition belongs to
    pub subject: String,
    pub section: String,
    /// laws a note line is about (empty for operative text)
    pub laws: Vec<String>,
    /// sections of those laws the note line names ("70431")
    pub law_sections: Vec<String>,
    /// taxable-year-begins, placed-in-service, paid-or-incurred, ... or other
    pub trigger: String,
    /// after, before, on-or-after, on-or-before
    pub bound: String,
    /// ISO date
    pub date: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TakingEffect {
    pub amendment: String,
    pub timing: String,
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap_or_else(|e| panic!("bad regex {p}: {e}"))
}

const MONTHS: [(&str, u32); 24] = [
    ("january", 1), ("february", 2), ("march", 3), ("april", 4), ("may", 5), ("june", 6),
    ("july", 7), ("august", 8), ("september", 9), ("october", 10), ("november", 11), ("december", 12),
    ("jan", 1), ("feb", 2), ("mar", 3), ("apr", 4), ("jun", 6), ("jul", 7),
    ("aug", 8), ("sept", 9), ("sep", 9), ("oct", 10), ("nov", 11), ("dec", 12),
];

const DATE: &str = r"(?:(January|February|March|April|May|June|July|August|September|October|November|December|Jan\.|Feb\.|Mar\.|Apr\.|June|July|Aug\.|Sept\.|Oct\.|Nov\.|Dec\.)\s+(\d{1,2}),\s+(\d{4})|((?:19|20)\d{2})(?![\d\u2013-]))";

static RE_BOUND: LazyLock<Regex> = LazyLock::new(|| {
    re(&format!(
        r"(?i)\b(on or after|on or before|not later than|no later than|prior to|after|before|through)\s+(?:the date of (?:the )?enactment of (?:this|such) (?:Act|section|subsection|paragraph|title)\s*\[)?{DATE}"
    ))
});
static RE_YEAR_LINE: LazyLock<Regex> = LazyLock::new(|| re(r"^(\d{4})\s*[\u2014-]"));
static RE_TARGET: LazyLock<Regex> = LazyLock::new(|| {
    re(r"^(?:\d{4}\s*[\u2014-]\s*)?(Subsecs?\.|Subsections?|Pars?\.|Subpars?\.|Cls?\.)\s*((?:\([A-Za-z0-9]{1,6}\))+)")
});
static RE_PIN: LazyLock<Regex> = LazyLock::new(|| re(r"\(([A-Za-z0-9]{1,6})\)"));
static RE_PL_TEXT: LazyLock<Regex> =
    LazyLock::new(|| re(r"Pub\.\s*L\.\s*(\d{2,3})[\u2013-](\d{1,4})(?:,\s*(?:div\.\s*\w+,\s*)?(?:title\s*[IVXLC]+,\s*)?\u00a7+\s*(\d+[A-Za-z]?))?"));
static RE_LAW_SECTIONS: LazyLock<Regex> = LazyLock::new(|| re(r"\b(?:sections?|\u00a7\u00a7?)\s+(\d{1,5}[A-Za-z]?)((?:\s*\([^)]{1,8}\))*)((?:[^.;]{0,120}?(?:,|and|or)\s+(?:\d{1,5}[A-Za-z]?))*)?"));
static RE_NUMS: LazyLock<Regex> = LazyLock::new(|| re(r"(?<![\(\w])(\d{3,5}[A-Za-z]?)(?![\w\)])"));
static RE_ACTION: LazyLock<Vec<(&'static str, Regex)>> = LazyLock::new(|| {
    vec![
        ("redesignated", re(r"(?i)\bredesignated\b")),
        ("repealed", re(r"(?i)\brepealed\b")),
        ("amended-generally", re(r"(?i)\bamended\b[^.]{0,80}\bgenerally\b")),
        ("struck", re(r"(?i)\bstruck (?:out|it)?\b")),
        ("substituted", re(r"(?i)\bsubstituted\b")),
        ("inserted", re(r"(?i)\binserted\b")),
        ("added", re(r"(?i)\badded\b")),
    ]
});

/// What a date is measured against, from the words just before the bound.
fn trigger_of(before: &str) -> &'static str {
    let b = before.to_lowercase();
    let tail: String = b.chars().rev().take(140).collect::<String>().chars().rev().collect();
    let t = tail.as_str();
    let has = |w: &str| t.contains(w);
    if has("taxable year") || has("taxable years") {
        if t.rfind("ending").unwrap_or(0) > t.rfind("beginning").unwrap_or(0) { "taxable-year-ends" } else { "taxable-year-begins" }
    } else if has("plan year") {
        "plan-year-begins"
    } else if has("calendar year") {
        "calendar-year"
    } else if has("placed in service") {
        "placed-in-service"
    } else if has("construction") && has("begin") {
        "construction-begins"
    } else if has("paid or incurred") || has("paid or accrued") {
        "paid-or-incurred"
    } else if has("dying") || has("decedent") {
        "decedent-dies"
    } else if has("gifts made") || has("transfers made") || has("transfer") {
        "transfer-made"
    } else if has("acquired") || has("acquisition") {
        "acquired"
    } else if has("issued") || has("issuance") {
        "issued"
    } else if has("sold") || has("sale") || has("exchange") {
        "sold"
    } else if has("distribution") {
        "distribution-made"
    } else if has("contribution") {
        "contribution-made"
    } else if has("wages") || has("remuneration") || has("services performed") || has("compensation") {
        "paid-for-services"
    } else if has("paid") || has("incurred") || has("payment") {
        "paid-or-incurred"
    } else if has("return") || has("filed") || has("due date") {
        "filing"
    } else if has("enactment") {
        "enactment"
    } else if has("period") || has("month") || has("quarter") {
        "period-begins"
    } else if has("entered into") || has("contract") || has("agreement") {
        "contract-made"
    } else {
        "other"
    }
}

fn bound_of(word: &str, trigger: &str, bare_year: bool) -> &'static str {
    match word.to_lowercase().as_str() {
        "on or after" => "on-or-after",
        "on or before" | "not later than" | "no later than" | "through" => "on-or-before",
        "prior to" | "before" => "before",
        _ => {
            let _ = (trigger, bare_year);
            "after"
        }
    }
}

fn month_num(m: &str) -> Option<u32> {
    let k = m.trim_end_matches('.').to_lowercase();
    MONTHS.iter().find(|(n, _)| *n == k).map(|(_, v)| *v)
}

/// The ISO date in a RE_BOUND match. A bare year after "after" means the end of that year
/// ("beginning after 2026" = after 2026-12-31); after "before", its start.
fn iso_of(m: &fancy_regex::Captures, bound: &str) -> Option<(String, bool)> {
    if let (Some(mo), Some(d), Some(y)) = (m.get(2), m.get(3), m.get(4)) {
        let mo = month_num(mo.as_str())?;
        let d: u32 = d.as_str().parse().ok()?;
        let y: i32 = y.as_str().parse().ok()?;
        if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
            return None;
        }
        return Some((format!("{y:04}-{mo:02}-{d:02}"), false));
    }
    let y: i32 = m.get(5)?.as_str().parse().ok()?;
    Some((if bound == "before" || bound == "on-or-after" { format!("{y:04}-01-01") } else { format!("{y:04}-12-31") }, true))
}

/// Every dated condition in a piece of text.
fn conditions(text: &str) -> Vec<(String, String, String, String)> {
    let mut out = Vec::new();
    for m in RE_BOUND.captures_iter(text).flatten() {
        let whole = m.get(0).unwrap();
        let before = &text[..whole.start()];
        let trig = trigger_of(before);
        let word = m.get(1).unwrap().as_str();
        let bare = m.get(5).is_some();
        // a bare year only counts where a year is what the text measures
        if bare && !(trig.ends_with("year-begins") || trig == "taxable-year-ends" || trig == "calendar-year") {
            continue;
        }
        let bound = bound_of(word, trig, bare);
        if let Some((iso, _)) = iso_of(&m, bound) {
            let start = before.char_indices().rev().nth(160).map(|(i, _)| i).unwrap_or(0);
            let snippet = norm(&text[start..whole.end()]);
            out.push((trig.to_string(), bound.to_string(), iso, snippet));
        }
    }
    out
}

/// /us/pl/119/21/tVII/s70431/b/4 -> ("/us/pl/119/21", "70431")
pub fn law_of_href(href: &str) -> Option<(String, String)> {
    let parts: Vec<&str> = href.trim_start_matches('/').split('/').collect();
    if parts.len() < 4 || parts[0] != "us" || parts[1] != "pl" {
        return None;
    }
    if !parts[2].chars().all(|c| c.is_ascii_digit()) || !parts[3].chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let law = format!("/us/pl/{}/{}", parts[2], parts[3]);
    let sec = parts[4..]
        .iter()
        .find(|p| p.starts_with('s') && p[1..].chars().next().is_some_and(|c| c.is_ascii_digit()))
        .map(|p| p[1..].to_string())
        .unwrap_or_default();
    Some((law, sec))
}

fn law_record(law: &str) -> Law {
    let p: Vec<&str> = law.trim_start_matches('/').split('/').collect();
    let congress = p.get(2).and_then(|x| x.parse().ok()).unwrap_or(0);
    let number = p.get(3).and_then(|x| x.parse().ok()).unwrap_or(0);
    Law { identifier: law.to_string(), citation: format!("Pub. L. {congress}-{number}"), congress, number, enacted: None }
}

/// All text under an element, keeping refs and dates (notes are written that way).
fn all_text(n: &Node) -> String {
    let mut s = String::new();
    for d in n.descendants() {
        if d.is_text() {
            s.push_str(d.text().unwrap_or(""));
        }
    }
    norm(&s)
}

fn section_of(n: &Node) -> Option<String> {
    n.ancestors().filter(|a| a.is_element() && local(a) == "section").find_map(|a| attr(&a, "identifier"))
}

/// Laws and their enactment dates: a `<ref href="/us/pl/...">` followed, with only
/// commas, titles and section numbers between, by a `<date date="...">`.
fn laws(doc: &Document, laws: &mut BTreeMap<String, Law>) {
    for r in doc.descendants().filter(|d| d.is_element() && local(d) == "ref") {
        let Some(href) = r.attribute("href") else { continue };
        let Some((law, _)) = law_of_href(href) else { continue };
        let entry = laws.entry(law.clone()).or_insert_with(|| law_record(&law));
        if entry.enacted.is_some() {
            continue;
        }
        let mut sib = r.next_sibling();
        let mut gap = 0usize;
        while let Some(s) = sib {
            if s.is_element() {
                if local(&s) == "date" {
                    if let Some(v) = s.attribute("date") {
                        if v.len() == 10 {
                            entry.enacted = Some(v.to_string());
                        }
                    }
                }
                break;
            }
            gap += s.text().unwrap_or("").len();
            if gap > 12 {
                break;
            }
            sib = s.next_sibling();
        }
    }
}

fn notes_by_topic<'a, 'i>(doc: &'a Document<'i>, topics: &[&str]) -> Vec<Node<'a, 'i>> {
    doc.descendants()
        .filter(|d| d.is_element() && local(d) == "note" && d.attribute("topic").is_some_and(|t| topics.contains(&t)))
        .collect()
}

fn paragraphs<'a, 'i>(note: &Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    note.descendants().filter(|d| d.is_element() && local(d) == "p").collect()
}

fn amendments(doc: &Document, units: &HashSet<String>, laws_map: &mut BTreeMap<String, Law>) -> Vec<Amendment> {
    let mut out = Vec::new();
    for note in notes_by_topic(doc, &["amendments"]) {
        let Some(section) = section_of(&note) else { continue };
        let mut year: Option<i64> = None;
        for p in paragraphs(&note) {
            let text = all_text(&p);
            if text.is_empty() {
                continue;
            }
            if let Ok(Some(m)) = RE_YEAR_LINE.captures(&text) {
                year = m[1].parse().ok();
            }
            let (target_text, target) = match RE_TARGET.captures(&text) {
                Ok(Some(m)) => {
                    let pins: Vec<String> = RE_PIN.captures_iter(&m[2]).flatten().map(|c| c[1].to_string()).collect();
                    let mut id = section.clone();
                    let mut best = section.clone();
                    for pin in &pins {
                        id = format!("{id}/{pin}");
                        if units.contains(&id) {
                            best = id.clone();
                        }
                    }
                    (norm(&format!("{} {}", &m[1], &m[2])), best)
                }
                _ => (String::new(), section.clone()),
            };
            let action = RE_ACTION.iter().find(|(_, r)| r.is_match(&text).unwrap_or(false)).map(|(a, _)| *a).unwrap_or("other");
            // the laws on this line: linked refs first, plain-text citations as a fallback
            let mut found: Vec<(String, String)> = p
                .descendants()
                .filter(|d| d.is_element() && local(d) == "ref")
                .filter_map(|d| d.attribute("href").and_then(law_of_href))
                .collect();
            if found.is_empty() {
                for m in RE_PL_TEXT.captures_iter(&text).flatten() {
                    found.push((format!("/us/pl/{}/{}", &m[1], &m[2]), m.get(3).map(|s| s.as_str().to_string()).unwrap_or_default()));
                }
            }
            let mut seen = HashSet::new();
            for (law, law_section) in found {
                if !seen.insert((law.clone(), law_section.clone())) {
                    continue;
                }
                laws_map.entry(law.clone()).or_insert_with(|| law_record(&law));
                out.push(Amendment {
                    identifier: format!("amendment:{}:{}", section, out.len() + 1),
                    section: section.clone(),
                    year,
                    target_text: target_text.clone(),
                    target: target.clone(),
                    law,
                    law_section,
                    action: action.to_string(),
                    text: text.chars().take(600).collect(),
                });
            }
        }
    }
    out
}

fn note_timings(doc: &Document, laws_map: &mut BTreeMap<String, Law>) -> Vec<Timing> {
    let mut out = Vec::new();
    let topics = ["effectiveDate", "effectiveDateOfAmendment", "terminationDate", "prospectiveAmendment"];
    for note in notes_by_topic(doc, &topics) {
        let Some(section) = section_of(&note) else { continue };
        let origin = note.attribute("topic").unwrap_or("").to_string();
        for p in paragraphs(&note) {
            let text = all_text(&p);
            if text.is_empty() {
                continue;
            }
            // laws: the first law named on the line is the one the line is about
            let mut laws: Vec<String> = Vec::new();
            let mut law_sections: Vec<String> = Vec::new();
            for d in p.descendants().filter(|d| d.is_element() && local(d) == "ref") {
                if let Some((law, sec)) = d.attribute("href").and_then(law_of_href) {
                    if !laws.contains(&law) {
                        laws.push(law.clone());
                    }
                    if laws.first() == Some(&law) && !sec.is_empty() && !law_sections.contains(&sec) {
                        law_sections.push(sec);
                    }
                }
            }
            if laws.is_empty() {
                if let Ok(Some(m)) = RE_PL_TEXT.captures(&text) {
                    laws.push(format!("/us/pl/{}/{}", &m[1], &m[2]));
                    if let Some(s) = m.get(3) {
                        law_sections.push(s.as_str().to_string());
                    }
                }
            }
            // "Amendment by section 70431(a)(1)-(3), (4)(B) of Pub. L. 119-21": the law's sections
            if let Some(i) = text.find("Amendment") {
                let head: String = text[i..].chars().take(200).collect();
                let head = head.split("Pub. L.").next().unwrap_or("");
                if let Ok(Some(m)) = RE_LAW_SECTIONS.captures(head) {
                    for n in std::iter::once(m[1].to_string())
                        .chain(m.get(3).map(|x| RE_NUMS.captures_iter(x.as_str()).flatten().map(|c| c[1].to_string()).collect::<Vec<_>>()).unwrap_or_default())
                    {
                        if !law_sections.contains(&n) {
                            law_sections.push(n);
                        }
                    }
                }
            }
            for l in &laws {
                laws_map.entry(l.clone()).or_insert_with(|| law_record(l));
            }
            for (trigger, bound, date, snippet) in conditions(&text) {
                out.push(Timing {
                    identifier: format!("timing:{}:{}", section, out.len() + 1),
                    origin: origin.clone(),
                    subject: section.clone(),
                    section: section.clone(),
                    laws: laws.iter().take(1).cloned().collect(),
                    law_sections: law_sections.clone(),
                    trigger,
                    bound,
                    date,
                    text: snippet,
                });
            }
        }
    }
    out
}

/// Text of a unit's own words, leaving out its subdivisions and notes.
fn own_words(el: &Node) -> String {
    fn walk(n: &Node, out: &mut String, top: bool) {
        for c in n.children() {
            if c.is_text() {
                out.push_str(c.text().unwrap_or(""));
            } else if c.is_element() {
                let name = local(&c);
                if non_operative(name) || name == "num" || name == "heading" || name == "quotedContent" {
                    continue;
                }
                if !top && crate::parse::SUBDIVISIONS.contains(&name) {
                    continue;
                }
                if top && crate::parse::SUBDIVISIONS.contains(&name) {
                    continue;
                }
                if name == "ref" && (c.attribute("class").unwrap_or("").contains("footnoteRef") || c.attribute("idref").is_some()) {
                    continue;
                }
                walk(&c, out, false);
            }
        }
        out.push(' ');
    }
    let mut s = String::new();
    walk(el, &mut s, true);
    norm(&s)
}

fn text_timings(doc: &Document) -> Vec<Timing> {
    let mut out = Vec::new();
    let subdivision = |n: &Node| n.is_element() && (local(n) == "section" || crate::parse::SUBDIVISIONS.contains(&local(n)));
    for el in doc.descendants().filter(subdivision) {
        // skip anything inside notes or quoted amendment text
        if el.ancestors().skip(1).any(|a| a.is_element() && (non_operative(local(&a)) || local(&a) == "quotedContent")) {
            continue;
        }
        let Some(id) = attr(&el, "identifier") else { continue };
        let section = if local(&el) == "section" { id.clone() } else { section_of(&el).unwrap_or_default() };
        if section.is_empty() {
            continue;
        }
        let words = own_words(&el);
        for (trigger, bound, date, snippet) in conditions(&words) {
            out.push(Timing {
                identifier: format!("timing:{}:{}", id, out.len() + 1),
                origin: "operative-text".into(),
                subject: id.clone(),
                section: section.clone(),
                laws: vec![],
                law_sections: vec![],
                trigger,
                bound,
                date,
                text: snippet,
            });
        }
    }
    out
}

/// Join Effective Date of Amendment lines to the amendments they govern.
fn taking_effect(amends: &[Amendment], timings: &[Timing]) -> Vec<TakingEffect> {
    let mut by_key: HashMap<(&str, &str), Vec<&Amendment>> = HashMap::new();
    for a in amends {
        by_key.entry((a.section.as_str(), a.law.as_str())).or_default().push(a);
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for t in timings.iter().filter(|t| t.origin == "effectiveDateOfAmendment" || t.origin == "prospectiveAmendment") {
        let Some(law) = t.laws.first() else { continue };
        let Some(list) = by_key.get(&(t.section.as_str(), law.as_str())) else { continue };
        for a in list {
            if !t.law_sections.is_empty() && !a.law_section.is_empty() && !t.law_sections.contains(&a.law_section) {
                continue;
            }
            if seen.insert((a.identifier.clone(), t.identifier.clone())) {
                out.push(TakingEffect { amendment: a.identifier.clone(), timing: t.identifier.clone() });
            }
        }
    }
    out
}

pub struct Temporal {
    pub laws: Vec<Law>,
    pub amendments: Vec<Amendment>,
    pub timings: Vec<Timing>,
    pub taking_effect: Vec<TakingEffect>,
}

pub fn extract(doc: &Document, units: &HashSet<String>) -> Temporal {
    let mut law_map = BTreeMap::new();
    laws(doc, &mut law_map);
    let amends = amendments(doc, units, &mut law_map);
    let mut timings = note_timings(doc, &mut law_map);
    timings.extend(text_timings(doc));
    let te = taking_effect(&amends, &timings);
    Temporal { laws: law_map.into_values().collect(), amendments: amends, timings, taking_effect: te }
}

#[cfg(test)]
mod t {
    use super::*;

    #[test]
    fn reads_dates() {
        let c = conditions("shall not apply to property placed in service after December 31, 2025, and before Jan. 1, 2030");
        assert_eq!(c.len(), 2);
        assert_eq!((c[0].0.as_str(), c[0].1.as_str(), c[0].2.as_str()), ("placed-in-service", "after", "2025-12-31"));
        assert_eq!((c[1].1.as_str(), c[1].2.as_str()), ("before", "2030-01-01"));
        let c = conditions("In the case of any taxable year beginning after 2026, the amount");
        assert_eq!((c[0].0.as_str(), c[0].1.as_str(), c[0].2.as_str()), ("taxable-year-begins", "after", "2026-12-31"));
        let c = conditions("shall apply to amounts paid after the date of the enactment of this Act [Dec. 22, 2017].");
        assert_eq!((c[0].0.as_str(), c[0].2.as_str()), ("paid-or-incurred", "2017-12-22"));
        assert!(conditions("section 1202 of the Revenue Reconciliation Act of 1993").is_empty());
    }

    #[test]
    fn reads_law_hrefs() {
        assert_eq!(law_of_href("/us/pl/119/21/tVII/s70431/b/4"), Some(("/us/pl/119/21".into(), "70431".into())));
        assert_eq!(law_of_href("/us/pl/119/21"), Some(("/us/pl/119/21".into(), "".into())));
        assert_eq!(law_of_href("/us/usc/t26/s1"), None);
    }
}
