//! Tests on a synthetic USLM fixture and made-up sentences. Run with `cargo test`.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::cite::{self, Context, Index};
use crate::load;
use crate::model::{Chunk, Provision, Ref, Section};
use crate::parse::{self, parse_href};

fn fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_usc26.xml")
}

// ------------------------------------------------------------ href targets
#[test]
fn href_section_with_pinpoint() {
    let r = parse_href("/us/usc/t26/s401/k/2");
    assert_eq!((r.target_id.as_str(), r.target_type.as_str(), r.pinpoint.as_str()), ("/us/usc/t26/s401", "section", "(k)(2)"));
}

#[test]
fn href_other_title() {
    let r = parse_href("/us/usc/t42/s1395");
    assert_eq!((r.target_title.as_deref(), r.target_type.as_str()), (Some("42"), "section"));
}

#[test]
fn href_hierarchy_unit() {
    let r = parse_href("/us/usc/t26/stA/ch1/schA");
    assert_eq!((r.target_id.as_str(), r.target_type.as_str()), ("/us/usc/t26/stA/ch1/schA", "subchapter"));
}

#[test]
fn href_public_law_and_statute() {
    assert_eq!(parse_href("/us/pl/115/97").target_kind, "public-law");
    assert_eq!(parse_href("/us/stat/131/2054").target_kind, "statute-at-large");
}

// ------------------------------------------------------------ whole pipeline
struct Built {
    dir: PathBuf,
    provisions: Vec<Provision>,
    sections: HashMap<String, Section>,
    chunks: Vec<Chunk>,
    refs: Vec<Ref>,
}

fn built() -> &'static Built {
    static B: OnceLock<Built> = OnceLock::new();
    B.get_or_init(|| {
        let dir = std::env::temp_dir().join(format!("usc-kg-test-{}", std::process::id()));
        parse::parse(&fixture(), &dir, 160).unwrap();
        Built {
            provisions: load::read_jsonl(&dir.join("provisions.jsonl")).unwrap(),
            sections: load::read_jsonl::<Section>(&dir.join("sections.jsonl")).unwrap().into_iter().map(|s| (s.identifier.clone(), s)).collect(),
            chunks: load::read_jsonl(&dir.join("chunks.jsonl")).unwrap(),
            refs: load::read_jsonl(&dir.join("references.jsonl")).unwrap(),
            dir,
        }
    })
}

#[test]
fn hierarchy() {
    let b = built();
    let kinds: Vec<&str> = b.provisions.iter().take(5).map(|p| p.kind.as_str()).collect();
    assert_eq!(kinds, ["title", "subtitle", "chapter", "subchapter", "part"]);
    let ids: HashSet<&str> = b.sections.keys().map(String::as_str).collect();
    assert_eq!(ids, HashSet::from(["/us/usc/t26/s1", "/us/usc/t26/s2", "/us/usc/t26/s3", "/us/usc/t26/s4"]));
    let s1 = b.provisions.iter().find(|p| p.identifier == "/us/usc/t26/s1").unwrap();
    assert_eq!(s1.parent.as_deref(), Some("/us/usc/t26/stA/ch1/schA/ptI"));
    assert_eq!(s1.citation, "26 U.S.C. \u{a7} 1");
}

#[test]
fn quoted_section_in_notes_ignored() {
    assert!(!built().sections.contains_key("/us/usc/t26/s777"));
}

#[test]
fn text_excludes_notes_and_footnotes() {
    let t = &built().sections["/us/usc/t26/s1"].text;
    assert!(t.contains("(a) General rule"));
    assert!(t.contains("continuation text follows"));
    assert!(!t.contains("amendment note"));
    assert!(!t.contains("Sample footnote"));
    assert!(t.find("(1) for sample").unwrap() < t.find("continuation text").unwrap());
}

#[test]
fn repealed_status() {
    assert_eq!(built().sections["/us/usc/t26/s3"].status, "repealed");
}

#[test]
fn chunks_respect_limit_and_cover_text() {
    let b = built();
    for c in &b.chunks {
        assert!(c.char_count <= 160, "{}", c.identifier);
    }
    let s4: Vec<&Chunk> = b.chunks.iter().filter(|c| c.section == "/us/usc/t26/s4").collect();
    assert!(s4.len() > 1);
    let joined = s4.iter().map(|c| c.text.as_str()).collect::<Vec<_>>().join(" ");
    for word in ["Alpha sentence one", "Bravo sentence three", "Charlie paragraph two"] {
        assert!(joined.contains(word), "{word}");
    }
}

#[test]
fn references() {
    let b = built();
    let text: Vec<&Ref> = b.refs.iter().filter(|r| r.context == "text").collect();
    let hrefs: HashSet<&str> = text.iter().map(|r| r.href.as_str()).collect();
    assert!(hrefs.contains("/us/usc/t26/s401/k/2"));
    assert!(hrefs.contains("/us/usc/t42/s1395"));
    assert!(!hrefs.contains("/us/usc/t26/s999")); // table of contents
    let notes: HashSet<&str> = b.refs.iter().filter(|r| r.context == "note").map(|r| r.href.as_str()).collect();
    assert_eq!(notes, HashSet::from(["/us/stat/68A/3", "/us/pl/99/514"]));
    // each text ref is attributed to the chunk whose text contains it
    let by_id: HashMap<&str, &Chunk> = b.chunks.iter().map(|c| (c.identifier.as_str(), c)).collect();
    for r in &text {
        assert!(by_id[r.citing.as_str()].text.contains(&r.ref_text), "{}", r.ref_text);
    }
    let unresolved: HashSet<&str> = text.iter().filter(|r| !r.resolved_in_corpus).map(|r| r.target_id.as_str()).collect();
    assert_eq!(unresolved, HashSet::from(["/us/usc/t26/s401", "/us/usc/t42/s1395", "/us/pl/115/97"]));
}

#[test]
fn typeql_generation_and_parsing() {
    let b = built();
    let batches: HashMap<&str, Vec<String>> = load::build_batches(&b.dir, false, false).unwrap().into_iter().collect();
    assert_eq!(batches["10-provisions"].len(), b.provisions.len());
    let stubs = batches["20-stubs"].join("\n");
    assert!(stubs.contains("\"/us/usc/t42/s1395\""));
    assert!(stubs.contains("\"42 U.S.C. \u{a7} 1395\""));
    assert!(stubs.contains("isa section"));
    assert!(!stubs.contains("chapter ch"), "stub citations name the chapter number, not its identifier");
    assert!(batches["60-references"].iter().all(|q| q.starts_with("match ") && q.ends_with(';')));
    assert!(batches["50-external-authorities"].join("\n").contains("\"public-law\""));
    // every query, and the schema, must parse with TypeDB's TypeQL parser
    let all = load::build_batches(&b.dir, true, false).unwrap();
    let schema = Path::new(env!("CARGO_MANIFEST_DIR")).join("schema/schema.tql");
    let examples = Path::new(env!("CARGO_MANIFEST_DIR")).join("queries/examples.tql");
    load::check(&all, &schema, Some(&examples)).unwrap();
}

#[test]
fn typeql_parser_rejects_bad_query() {
    assert!(typeql::parse_query("insert $p isa section, has identifier ;").is_err());
}

#[test]
fn string_escaping() {
    assert_eq!(load::q("say \"hi\" \\ there"), "\"say \\\"hi\\\" \\\\ there\"");
    // newlines stay raw inside a string, and TypeQL accepts that
    assert!(typeql::parse_query(&format!("insert $c isa chunk, has body-text {};", load::q("line one\n  line two"))).is_ok());
}

// ------------------------------------------------------------ plain-text citations
fn ix() -> &'static Index {
    static IX: OnceLock<Index> = OnceLock::new();
    IX.get_or_init(|| {
        let p = |id: &str, kind: &str, num: &str, parent: Option<&str>| Provision {
            identifier: id.into(),
            kind: kind.into(),
            num: num.into(),
            heading: String::new(),
            parent: parent.map(Into::into),
            status: String::new(),
            order: 0,
            citation: String::new(),
            title_number: Some("26".into()),
        };
        let mut provs = vec![
            p("/us/usc/t26", "title", "26", None),
            p("/us/usc/t26/stA", "subtitle", "A", Some("/us/usc/t26")),
            p("/us/usc/t26/stA/ch1", "chapter", "1", Some("/us/usc/t26/stA")),
            p("/us/usc/t26/stA/ch1/schA", "subchapter", "A", Some("/us/usc/t26/stA/ch1")),
            p("/us/usc/t26/stA/ch1/schB", "subchapter", "B", Some("/us/usc/t26/stA/ch1")),
        ];
        for n in ["1", "2", "3", "4", "5", "401", "403", "408", "1400Z-2"] {
            provs.push(p(&format!("/us/usc/t26/s{n}"), "section", n, Some("/us/usc/t26/stA/ch1/schA")));
        }
        Index::build(&provs)
    })
}

fn cites(text: &str) -> Vec<(String, String, String)> {
    let ctx = Context {
        section_id: "/us/usc/t26/s4".into(),
        source_unit: "/us/usc/t26/s4/b/2".into(),
        source_path: vec!["b".into(), "2".into()],
        source_kinds: vec!["subsection".into(), "paragraph".into()],
    };
    cite::extract(text, &ctx, ix())
        .into_iter()
        .map(|r| (r.target_id.rsplit('/').next().unwrap().to_string(), r.pinpoint, r.scope.unwrap_or_default()))
        .collect()
}

fn c(id: &str, pin: &str, scope: &str) -> (String, String, String) {
    (id.into(), pin.into(), scope.into())
}

#[test]
fn cite_section_with_pinpoint() {
    assert_eq!(cites("as defined in section 401(k)(2)."), [c("s401", "(k)(2)", "title-26")]);
}

#[test]
fn cite_list_and_range() {
    let got: Vec<String> = cites("under sections 401(a), 403(a), and 408 and sections 1 through 3").into_iter().map(|g| g.0).collect();
    assert_eq!(got, ["s401", "s403", "s408", "s1", "s2", "s3"]);
}

#[test]
fn cite_other_act_skipped_and_other_title_kept() {
    assert!(cites("section 1902 of the Social Security Act").is_empty());
    assert!(cites("section 5 or 6 (as the case may be) of the Peace Corps Act").is_empty());
    assert_eq!(cites("section 1324 of title 31"), [c("s1324", "", "other-title")]);
    assert!(cites("section 500.20(s)(1) of title 29, Code of Federal Regulations").is_empty());
}

#[test]
fn cite_numbers_that_are_not_sections() {
    assert_eq!(cites("under section 4101, 4.3 cents per gallon"), [c("s4101", "", "title-26")]);
}

#[test]
fn cite_chains_and_relative() {
    assert_eq!(cites("subparagraph (F) of section 1(a)"), [c("s1", "(a)(F)", "title-26")]);
    assert_eq!(cites("paragraph (3)"), [c("s4", "(b)(3)", "same-section")]);
    assert_eq!(cites("subsection (c)(1) of this section"), [c("s4", "(c)(1)", "same-section")]);
    assert_eq!(cites("subparagraph (A) or (B)"), [c("s4", "(b)(2)(A)", "same-section"), c("s4", "(b)(2)(B)", "same-section")]);
}

#[test]
fn cite_dashed_section_number() {
    assert_eq!(cites("section 1400Z\u{2013}2(a)"), [c("s1400Z-2", "(a)", "title-26")]);
}

#[test]
fn cite_hierarchy() {
    assert_eq!(cites("for purposes of this chapter"), [c("ch1", "", "title-26")]);
    assert_eq!(cites("subchapter B of chapter 1"), [c("schB", "", "title-26")]);
    assert_eq!(cites("subchapter B"), [c("schB", "", "title-26")]);
    assert!(cites("part A of title XVIII of the Social Security Act").is_empty());
}

#[test]
fn cite_text_inside_links_not_double_counted() {
    assert!(cites(&format!("section 7545 of {}", cite::MASK)).is_empty());
}

// ------------------------------------------------------------ audit layer
#[test]
fn audit_layer_facts() {
    use crate::audit::{Definition, Flag, Sunset, Unit};
    let xml = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_audit.xml");
    let dir = std::env::temp_dir().join(format!("usc-kg-audit-test-{}", std::process::id()));
    crate::audit::run(&xml, &dir).unwrap();
    let units: Vec<Unit> = load::read_jsonl(&dir.join("units.jsonl")).unwrap();
    let flags: Vec<Flag> = load::read_jsonl(&dir.join("flags.jsonl")).unwrap();
    let defs: Vec<Definition> = load::read_jsonl(&dir.join("definitions.jsonl")).unwrap();
    let suns: Vec<Sunset> = load::read_jsonl(&dir.join("sunsets.jsonl")).unwrap();
    // two subsections designated (b): the second is marked and gets its own identifier
    assert_eq!(units.len(), 3);
    assert_eq!(units.iter().filter(|u| u.duplicate).count(), 1);
    assert!(units.iter().any(|u| u.identifier == "/us/usc/t26/s10/b~2"));
    // the OLRC footnote is read as a wrong cross-reference
    assert_eq!(flags.len(), 1);
    assert_eq!(flags[0].category, "wrong-cross-reference");
    // one plain definition with its scope, one borrowed from section 30(c)(1)
    let widget = defs.iter().find(|d| d.term == "sample widget").unwrap();
    assert_eq!((widget.form.as_str(), widget.scope_kind.as_str()), ("means", "chapter"));
    let gadget = defs.iter().find(|d| d.term == "sample gadget").unwrap();
    assert_eq!(gadget.form, "meaning-given");
    assert_eq!(gadget.lender_href.as_deref(), Some("/us/usc/t26/s30/c/1"));
    // the sunset clause and its year
    assert_eq!(suns.len(), 1);
    assert_eq!(suns[0].year, 2020);
    let _ = std::fs::remove_dir_all(&dir);
}
