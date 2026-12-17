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
    Ok(vec![
        ("10-provisions", provision_inserts(&provisions, &sections)),
        ("20-stubs", stub_inserts(&plain, &known)),
        ("30-containment", containment_inserts(&provisions)),
        ("40-chunks", chunk_inserts(&chunks)),
        ("50-external-authorities", external_inserts(&plain)),
        ("60-references", reference_inserts(&deduped)),
    ])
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
