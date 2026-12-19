//! Turn the parsed JSONL into TypeQL, check it with TypeDB's own TypeQL parser,
//! and load it into TypeDB 3.x.
//!
//! Loading order: schema, provisions (with stubs for cited-but-absent provisions),
//! containment, chunks and chunking, external authorities, references.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::Path;

use anyhow::{bail, Context as _, Result};
use serde::de::DeserializeOwned;

use crate::model::{Chunk, Provision, Ref, Section};

const PROVISION_KINDS: [&str; 9] =
    ["title", "subtitle", "chapter", "subchapter", "part", "subpart", "division", "subdivision", "section"];

/// TypeQL string literal.
pub fn q(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn has(attr: &str, value: Option<&str>) -> String {
    match value {
        Some(v) if !v.is_empty() => format!(", has {attr} {}", q(v)),
        _ => String::new(),
    }
}

fn has_int(attr: &str, value: u64) -> String {
    format!(", has {attr} {value}")
}

fn has_bool(attr: &str, value: bool) -> String {
    format!(", has {attr} {value}")
}

pub fn read_jsonl<T: DeserializeOwned>(path: &Path) -> Result<Vec<T>> {
    let fh = fs::File::open(path).with_context(|| format!("reading {}", path.display()))?;
    let mut out = Vec::new();
    for (i, line) in BufReader::new(fh).lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        out.push(serde_json::from_str(&line).with_context(|| format!("{} line {}", path.display(), i + 1))?);
    }
    Ok(out)
}

// ------------------------------------------------------------------ builders
fn provision_inserts(provisions: &[Provision], sections: &HashMap<String, Section>) -> Vec<String> {
    provisions
        .iter()
        .map(|p| {
            let mut body = String::new();
            if p.kind == "section" {
                if let Some(s) = sections.get(&p.identifier) {
                    body = has("body-text", Some(&s.text)) + &has("source-credit", Some(&s.source_credit)) + &has_int("char-count", s.char_count);
                }
            }
            format!(
                "insert $p isa {}, has identifier {}{}{}{}{}{}{}{}{};",
                p.kind,
                q(&p.identifier),
                has("num", Some(&p.num)),
                has("heading", Some(&p.heading)),
                has("citation", Some(&p.citation)),
                has("status", Some(&p.status)),
                has("title-number", p.title_number.as_deref()),
                has_int("sort-order", p.order),
                has_bool("is-stub", false),
                body
            )
        })
        .collect()
}

fn stub_inserts(refs: &[Ref], known: &HashSet<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for r in refs {
        if r.target_kind != "usc" || known.contains(&r.target_id) || !seen.insert(r.target_id.clone()) {
            continue;
        }
        let kind = if PROVISION_KINDS.contains(&r.target_type.as_str()) { r.target_type.as_str() } else { "section" };
        // "/us/usc/t10/ch1606" -> "1606", "/us/usc/t42/s1395" -> "1395"
        let last = r.target_id.rsplit('/').next().unwrap_or("");
        let prefix = match kind {
            "section" => "s",
            "subtitle" => "st",
            "chapter" => "ch",
            "subchapter" => "sch",
            "part" => "pt",
            "subpart" => "spt",
            "division" => "d",
            "title" => "t",
            _ => "",
        };
        let num = last.strip_prefix(prefix).filter(|n| !n.is_empty()).unwrap_or(last);
        let title = r.target_title.as_deref().unwrap_or("None");
        let cit = if kind == "section" { format!("{title} U.S.C. \u{a7} {num}") } else { format!("{title} U.S.C. {kind} {num}") };
        out.push(format!(
            "insert $p isa {kind}, has identifier {}, has citation {}{}{};",
            q(&r.target_id),
            q(&cit),
            has("title-number", r.target_title.as_deref()),
            has_bool("is-stub", true)
        ));
    }
    out
}

fn containment_inserts(provisions: &[Provision]) -> Vec<String> {
    provisions
        .iter()
        .filter_map(|p| {
            p.parent.as_ref().map(|parent| {
                format!(
                    "match $c isa provision, has identifier {}; $m isa provision, has identifier {}; insert $r isa containment, links (container: $c, member: $m);",
                    q(parent),
                    q(&p.identifier)
                )
            })
        })
        .collect()
}

fn chunk_inserts(chunks: &[Chunk]) -> Vec<String> {
    chunks
        .iter()
        .map(|c| {
            format!(
                "match $s isa section, has identifier {}; insert $c isa chunk, has identifier {}{}{}{}{}{}{}{}; $r isa chunking, links (section: $s, chunk: $c);",
                q(&c.section),
                q(&c.identifier),
                has_int("ordinal", c.ordinal),
                has("citation", Some(&c.citation)),
                has("context-header", Some(&c.context_header)),
                has("start-unit", Some(&c.start_unit)),
                has("end-unit", Some(&c.end_unit)),
                has("body-text", Some(&c.text)),
                has_int("char-count", c.char_count)
            )
        })
        .collect()
}

fn external_inserts(refs: &[Ref]) -> Vec<String> {
    let mut seen = HashSet::new();
    refs.iter()
        .filter(|r| r.target_kind != "usc" && seen.insert(r.target_id.clone()))
        .map(|r| format!("insert $a isa external-authority, has identifier {}, has authority-kind {};", q(&r.target_id), q(&r.target_kind)))
        .collect()
}

/// One relation per (citing, target, pinpoint, context); count repeats.
pub fn dedupe_refs(refs: Vec<Ref>) -> Vec<(Ref, u64)> {
    let mut pos: HashMap<(String, String, String, String), usize> = HashMap::new();
    let mut out: Vec<(Ref, u64)> = Vec::new();
    for r in refs {
        let key = (r.citing.clone(), r.target_id.clone(), r.pinpoint.clone(), r.context.clone());
        match pos.get(&key) {
            Some(&i) => out[i].1 += 1,
            None => {
                pos.insert(key, out.len());
                out.push((r, 1));
            }
        }
    }
    out
}

fn reference_inserts(refs: &[(Ref, u64)]) -> Vec<String> {
    refs.iter()
        .map(|(r, n)| {
            let citing = if r.citing_kind == "chunk" { "chunk" } else { "section" };
            let cited = if r.target_kind == "usc" { "provision" } else { "external-authority" };
            format!(
                "match $a isa {citing}, has identifier {}; $b isa {cited}, has identifier {}; insert $r isa reference, links (citing: $a, cited: $b){}{}{}{}{}{}{}{};",
                q(&r.citing),
                q(&r.target_id),
                has("href", Some(&r.href)),
                has("ref-text", Some(&r.ref_text)),
                has("pinpoint", Some(&r.pinpoint)),
                has("ref-context", Some(&r.context)),
                has("source-unit", Some(&r.source_unit)),
                has_int("occurrences", *n),
                has("ref-method", Some(&r.method)),
                has("ref-scope", r.scope.as_deref())
            )
        })
        .collect()
}

// ------------------------------------------------------------------ audit layer
fn audit_batches(build: &Path, provisions: &[Provision], refs: &[(Ref, u64)]) -> Result<Batches> {
    use crate::audit::{Definition, Flag, Sunset, Unit};
    let units: Vec<Unit> = read_jsonl(&build.join("units.jsonl"))?;
    let flags: Vec<Flag> = read_jsonl(&build.join("flags.jsonl"))?;
    let defs: Vec<Definition> = read_jsonl(&build.join("definitions.jsonl"))?;
    let suns: Vec<Sunset> = read_jsonl(&build.join("sunsets.jsonl"))?;
    let mut known: HashSet<String> = provisions.iter().map(|p| p.identifier.clone()).collect();
    known.extend(units.iter().map(|u| u.identifier.clone()));
    let unit_ids: HashSet<&str> = units.iter().map(|u| u.identifier.as_str()).collect();

    let unit_inserts = units
        .iter()
        .map(|u| {
            format!(
                "insert $u isa unit, has identifier {}, has unit-kind {}, has num {}{}{}, has title-number \"26\", has is-stub false, has duplicate-designation {};",
                q(&u.identifier),
                q(&u.kind),
                q(&u.num),
                if u.heading.is_empty() { String::new() } else { format!(", has heading {}", q(&u.heading)) },
                has("status", Some(&u.status)),
                u.duplicate
            )
        })
        .collect();
    let unit_containment = units
        .iter()
        .map(|u| {
            format!(
                "match $p isa provision, has identifier {}; $u isa unit, has identifier {}; insert $x isa containment, links (container: $p, member: $u);",
                q(&u.parent),
                q(&u.identifier)
            )
        })
        .collect();
    // every Title 26 citation in operative text that names a subdivision: TypeDB links it
    // to the unit only if that unit exists
    let mut seen = HashSet::new();
    let pinpoints = refs
        .iter()
        .filter(|(r, _)| r.context == "text" && r.citing_kind == "chunk" && r.target_title.as_deref() == Some("26") && !r.pinpoint.is_empty())
        .filter(|(r, _)| seen.insert((r.citing.clone(), r.href.clone())))
        .map(|(r, _)| {
            format!(
                "match $c isa chunk, has identifier {}; $u isa unit, has identifier {}; insert $l isa pinpoint-link, links (citing: $c, target: $u), has href {};",
                q(&r.citing),
                q(&r.href),
                q(&r.href)
            )
        })
        .collect();
    let mut flag_inserts = Vec::new();
    for f in &flags {
        flag_inserts.push(format!(
            "insert $f isa editorial-flag, has identifier {}, has flag-source {}, has flag-category {}, has flag-text {}{};",
            q(&f.identifier),
            q(&f.source),
            q(&f.category),
            q(&f.text),
            if f.context.is_empty() { String::new() } else { format!(", has context-text {}", q(&f.context)) }
        ));
    }
    let flagging = flags
        .iter()
        .filter_map(|f| {
            let loc = [&f.location, &f.section].into_iter().find(|l| known.contains(l.as_str()))?;
            Some(format!(
                "match $f isa editorial-flag, has identifier {}; $p isa provision, has identifier {}; insert $x isa flagging, links (flag: $f, location: $p);",
                q(&f.identifier),
                q(loc)
            ))
        })
        .collect();
    let def_inserts = defs
        .iter()
        .map(|d| {
            format!(
                "insert $d isa definition, has identifier {}, has term {}, has definition-form {}, has scope-kind {}, has scope-phrase {}, has definition-text {}{}{};",
                q(&d.identifier),
                q(&d.term),
                q(&d.form),
                q(&d.scope_kind),
                q(&d.scope_phrase),
                q(&d.text),
                d.lender_scope.as_ref().map(|x| format!(", has lender-scope {}", q(x))).unwrap_or_default(),
                d.lender_text.as_ref().map(|x| format!(", has lender-text {}", q(x))).unwrap_or_default()
            )
        })
        .collect();
    let defining = defs
        .iter()
        .filter(|d| known.contains(&d.unit))
        .map(|d| {
            format!(
                "match $d isa definition, has identifier {}; $p isa provision, has identifier {}; insert $x isa defining, links (definition: $d, definer: $p);",
                q(&d.identifier),
                q(&d.unit)
            )
        })
        .collect();
    let borrowing = defs
        .iter()
        .filter_map(|d| {
            let href = d.lender_href.as_ref()?;
            let sec = d.lender_section.as_ref()?;
            let lender = if unit_ids.contains(href.as_str()) || known.contains(href) { href } else { sec };
            if !known.contains(lender) {
                return None;
            }
            Some(format!(
                "match $d isa definition, has identifier {}; $p isa provision, has identifier {}; insert $x isa borrowing, links (borrower: $d, lender: $p), has href {};",
                q(&d.identifier),
                q(lender),
                q(href)
            ))
        })
        .collect();
    let mut sunset_inserts = Vec::new();
    for x in &suns {
        sunset_inserts.push(format!(
            "insert $s isa sunset, has identifier {}, has sunset-date {}, has sunset-year {}, has definition-text {};",
            q(&x.identifier),
            q(&x.date),
            x.year,
            q(&x.text)
        ));
    }
    let sunsetting = suns
        .iter()
        .filter(|x| known.contains(&x.unit))
        .map(|x| {
            format!(
                "match $s isa sunset, has identifier {}; $p isa provision, has identifier {}; insert $x isa sunsetting, links (clause: $s, subject: $p);",
                q(&x.identifier),
                q(&x.unit)
            )
        })
        .collect();
    let mut out: Batches = vec![
        ("70-units", unit_inserts),
        ("71-unit-containment", unit_containment),
        ("72-pinpoint-links", pinpoints),
        ("73-editorial-flags", flag_inserts),
        ("74-flagging", flagging),
        ("75-definitions", def_inserts),
        ("76-defining", defining),
        ("77-borrowing", borrowing),
        ("78-sunsets", sunset_inserts),
        ("79-sunsetting", sunsetting),
    ];
    if build.join("timings.jsonl").exists() {
        out.extend(temporal_batches(build, &known)?);
    }
    let rel = build.join("relationships.json");
    if rel.exists() {
        out.extend(crate::relations::batches(&crate::relations::read(&rel)?, &known));
    }
    Ok(out)
}

// ------------------------------------------------------------------ temporal layer
fn temporal_batches(build: &Path, known: &HashSet<String>) -> Result<Batches> {
    use crate::temporal::{Amendment, Law, TakingEffect, Timing};
    let laws: Vec<Law> = read_jsonl(&build.join("laws.jsonl"))?;
    let amends: Vec<Amendment> = read_jsonl(&build.join("amendments.jsonl"))?;
    let timings: Vec<Timing> = read_jsonl(&build.join("timings.jsonl"))?;
    let te: Vec<TakingEffect> = read_jsonl(&build.join("taking-effect.jsonl"))?;
    let law_ids: HashSet<&str> = laws.iter().map(|l| l.identifier.as_str()).collect();
    let law_inserts = laws
        .iter()
        .map(|l| {
            format!(
                "insert $l isa public-law, has identifier {}, has citation {}, has congress {}, has law-number {}{};",
                q(&l.identifier),
                q(&l.citation),
                l.congress,
                l.number,
                l.enacted.as_ref().map(|d| format!(", has enacted-on {d}")).unwrap_or_default()
            )
        })
        .collect();
    let amend_inserts = amends
        .iter()
        .map(|a| {
            format!(
                "insert $a isa amendment, has identifier {}, has amendment-action {}{}{}{}, has definition-text {};",
                q(&a.identifier),
                q(&a.action),
                a.year.map(|y| format!(", has amendment-year {y}")).unwrap_or_default(),
                has("target-text", Some(&a.target_text)),
                has("law-section", Some(&a.law_section)),
                q(&a.text)
            )
        })
        .collect();
    let amending = amends
        .iter()
        .filter(|a| known.contains(&a.target) && law_ids.contains(a.law.as_str()))
        .map(|a| {
            format!(
                "match $a isa amendment, has identifier {}; $l isa public-law, has identifier {}; $p isa provision, has identifier {}; insert $x isa amending, links (amendment: $a, law: $l, amended: $p);",
                q(&a.identifier),
                q(&a.law),
                q(&a.target)
            )
        })
        .collect();
    let time_inserts = timings
        .iter()
        .map(|t| {
            let secs: String = t.law_sections.iter().map(|s| format!(", has law-section {}", q(s))).collect();
            format!(
                "insert $t isa time-condition, has identifier {}, has time-origin {}, has time-trigger {}, has time-bound {}, has bound-date {}{}, has definition-text {};",
                q(&t.identifier),
                q(&t.origin),
                q(&t.trigger),
                q(&t.bound),
                t.date,
                secs,
                q(&t.text)
            )
        })
        .collect();
    let timing_links = timings
        .iter()
        .filter(|t| known.contains(&t.subject))
        .map(|t| match t.laws.first().filter(|l| law_ids.contains(l.as_str())) {
            Some(l) => format!(
                "match $t isa time-condition, has identifier {}; $p isa provision, has identifier {}; $l isa public-law, has identifier {}; insert $x isa timing, links (condition: $t, subject: $p, law: $l);",
                q(&t.identifier),
                q(&t.subject),
                q(l)
            ),
            None => format!(
                "match $t isa time-condition, has identifier {}; $p isa provision, has identifier {}; insert $x isa timing, links (condition: $t, subject: $p);",
                q(&t.identifier),
                q(&t.subject)
            ),
        })
        .collect();
    let effect = te
        .iter()
        .map(|e| {
            format!(
                "match $a isa amendment, has identifier {}; $t isa time-condition, has identifier {}; insert $x isa taking-effect, links (amendment: $a, condition: $t);",
                q(&e.amendment),
                q(&e.timing)
            )
        })
        .collect();
    Ok(vec![
        ("80-public-laws", law_inserts),
        ("81-amendments", amend_inserts),
        ("82-amending", amending),
        ("83-time-conditions", time_inserts),
        ("84-timing", timing_links),
        ("85-taking-effect", effect),
    ])
}

pub type Batches = Vec<(&'static str, Vec<String>)>;

pub fn build_batches(build: &Path, include_notes: bool, skip_same_section: bool) -> Result<Batches> {
    let provisions: Vec<Provision> = read_jsonl(&build.join("provisions.jsonl"))?;
    let sections: HashMap<String, Section> =
        read_jsonl::<Section>(&build.join("sections.jsonl"))?.into_iter().map(|s| (s.identifier.clone(), s)).collect();
    let chunks: Vec<Chunk> = read_jsonl(&build.join("chunks.jsonl"))?;
    let refs: Vec<Ref> = read_jsonl::<Ref>(&build.join("references.jsonl"))?
        .into_iter()
        .filter(|r| (include_notes || r.context == "text") && !(skip_same_section && r.scope.as_deref() == Some("same-section")))
        .collect();
    let deduped = dedupe_refs(refs);
    let plain: Vec<Ref> = deduped.iter().map(|(r, _)| r.clone()).collect();
    let known: HashSet<String> = provisions.iter().map(|p| p.identifier.clone()).collect();
    let audit = if build.join("units.jsonl").exists() { audit_batches(build, &provisions, &deduped)? } else { vec![] };
    let mut batches: Batches = vec![
        ("10-provisions", provision_inserts(&provisions, &sections)),
        ("20-stubs", stub_inserts(&plain, &known)),
        ("30-containment", containment_inserts(&provisions)),
        ("40-chunks", chunk_inserts(&chunks)),
        ("50-external-authorities", external_inserts(&plain)),
        ("60-references", reference_inserts(&deduped)),
    ];
    batches.extend(audit);
    Ok(batches)
}

// ------------------------------------------------------------------ outputs
pub fn emit(batches: &Batches, schema_path: &Path, out: &Path) -> Result<()> {
    fs::create_dir_all(out)?;
    fs::copy(schema_path, out.join("00-schema.tql"))?;
    for (name, queries) in batches {
        let mut fh = BufWriter::new(fs::File::create(out.join(format!("{name}.tql")))?);
        for query in queries {
            fh.write_all(query.as_bytes())?;
            fh.write_all(b"\n\n")?;
        }
        fh.flush()?;
        println!("{name}: {} queries", queries.len());
    }
    Ok(())
}

/// Parse the schema and every query with TypeDB's own TypeQL parser (the `typeql` crate).
/// This catches syntax errors without a server; it can't catch type errors.
pub fn check(batches: &Batches, schema_path: &Path, examples: Option<&Path>) -> Result<()> {
    let schema = fs::read_to_string(schema_path)?;
    typeql::parse_query(&schema).map_err(|e| anyhow::anyhow!("schema: {e}"))?;
    println!("schema: parses");
    if let Some(ex) = examples.filter(|p| p.exists()) {
        let n = typeql::parse_queries(&fs::read_to_string(ex)?).map_err(|e| anyhow::anyhow!("{}: {e}", ex.display()))?.len();
        println!("{}: {n} queries parse", ex.display());
    }
    let mut failed = 0usize;
    for (name, queries) in batches {
        let mut bad = 0usize;
        for query in queries {
            if let Err(e) = typeql::parse_query(query) {
                if bad < 3 {
                    let head: String = query.chars().take(200).collect();
                    eprintln!("{name}: does not parse: {head}...\n{e}\n");
                }
                bad += 1;
            }
        }
        println!("{name}: {} queries, {bad} failed to parse", queries.len());
        failed += bad;
    }
    if failed > 0 {
        bail!("{failed} queries failed to parse");
    }
    Ok(())
}

pub struct LoadOptions<'a> {
    pub address: &'a str,
    pub username: &'a str,
    pub password: &'a str,
    pub database: &'a str,
    pub batch_size: usize,
    pub recreate: bool,
}

pub async fn load(batches: &Batches, schema_path: &Path, o: &LoadOptions<'_>) -> Result<()> {
    use typedb_driver::{Addresses, Credentials, DriverOptions, DriverTlsConfig, TransactionType, TypeDBDriver};

    let driver = TypeDBDriver::new(
        Addresses::try_from_address_str(o.address)?,
        Credentials::new(o.username, o.password),
        DriverOptions::new(DriverTlsConfig::disabled()),
    )
    .await?;
    let dbs = driver.databases();
    if dbs.contains(o.database).await? {
        if !o.recreate {
            bail!("database {:?} exists; pass --recreate to replace it", o.database);
        }
        dbs.get(o.database).await?.delete().await?;
    }
    dbs.create(o.database).await?;

    let schema = fs::read_to_string(schema_path)?;
    let tx = driver.transaction(o.database, TransactionType::Schema).await?;
    tx.query(schema).await?;
    tx.commit().await?;
    println!("schema loaded");

    for (name, queries) in batches {
        let started = std::time::Instant::now();
        for batch in queries.chunks(o.batch_size.max(1)) {
            let tx = driver.transaction(o.database, TransactionType::Write).await?;
            let answers = futures::future::join_all(batch.iter().map(|query| tx.query(query))).await;
            for (answer, query) in answers.into_iter().zip(batch) {
                answer.with_context(|| format!("{name}: {}", query.chars().take(200).collect::<String>()))?;
            }
            tx.commit().await?;
        }
        println!("{name}: {} loaded in {:.1}s", queries.len(), started.elapsed().as_secs_f64());
    }
    Ok(())
}

/// Run read queries (one or more in a file, or one given inline) and print the answers.
pub async fn query(o: &LoadOptions<'_>, text: &str, limit: usize) -> Result<()> {
    use futures::StreamExt;
    use typedb_driver::{Addresses, Credentials, DriverOptions, DriverTlsConfig, TransactionType, TypeDBDriver};

    // split into queries with TypeDB's parser; separate queries in a file with `end;`
    let mut queries: Vec<String> = Vec::new();
    let mut rest = text;
    while !rest.trim().is_empty() {
        let (_, end) = typeql::parse_query_from(rest).map_err(|e| anyhow::anyhow!("{e}"))?;
        let q = rest[..end].trim();
        let q = q.strip_suffix("end;").unwrap_or(q).trim_end();
        let body: Vec<&str> = q.lines().filter(|l| !l.trim_start().starts_with('#')).collect();
        queries.push(body.join("\n").trim().to_string());
        rest = &rest[end..];
    }
    let driver = TypeDBDriver::new(
        Addresses::try_from_address_str(o.address)?,
        Credentials::new(o.username, o.password),
        DriverOptions::new(DriverTlsConfig::disabled()),
    )
    .await?;
    for (i, query) in queries.iter().enumerate() {
        println!("--- query {}\n{query}", i + 1);
        let tx = driver.transaction(o.database, TransactionType::Read).await?;
        let answer = tx.query(&query).await?;
        let mut shown = 0usize;
        let mut total = 0usize;
        if answer.is_document_stream() {
            let mut docs = answer.into_documents();
            while let Some(doc) = docs.next().await {
                let doc = doc?;
                total += 1;
                if shown < limit {
                    println!("{}", doc.into_json());
                    shown += 1;
                }
            }
        } else if answer.is_row_stream() {
            let mut rows = answer.into_rows();
            while let Some(row) = rows.next().await {
                let row = row?;
                total += 1;
                if shown < limit {
                    println!("{row}");
                    shown += 1;
                }
            }
        }
        println!("({total} answers{})", if total > shown { format!(", first {shown} shown") } else { String::new() });
    }
    Ok(())
}
