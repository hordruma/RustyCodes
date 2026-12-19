//! usc-kg: US Code Title 26 into section chunks and a TypeDB knowledge graph of
//! its cross-references.
//!
//!   usc-kg fetch --zip xml_usc26@119-154.zip       unpack the OLRC zip into data/raw
//!   usc-kg parse data/raw/xml/usc26.xml            hierarchy, chunks, citations -> data/build
//!   usc-kg check                                   parse every TypeQL query offline
//!   usc-kg emit --out data/typeql                  write the TypeQL files
//!   usc-kg load --recreate                         load into a running TypeDB 3.x server
//!   usc-kg query queries/examples.tql              run read queries against it

mod audit;
mod cite;
mod fetch;
mod load;
mod model;
mod parse;
mod relations;
mod temporal;
#[cfg(test)]
mod tests;

use std::path::PathBuf;

use anyhow::Result;
use clap::{Args, Parser, Subcommand};

#[derive(Parser)]
#[command(name = "usc-kg", version, about = "US Code Title 26 into chunks and a TypeDB knowledge graph of its cross-references")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Args)]
struct GraphArgs {
    /// folder written by `parse`
    #[arg(long, default_value = "data/build")]
    build: PathBuf,
    #[arg(long, default_value = "schema/schema.tql")]
    schema: PathBuf,
    /// also load references found in statutory and editorial notes
    #[arg(long)]
    include_notes: bool,
    /// leave out citations from a section to its own subdivisions
    #[arg(long)]
    skip_same_section: bool,
}

#[derive(Subcommand)]
enum Cmd {
    /// Download Title 26 from the OLRC, or unpack a zip you downloaded, into data/raw
    Fetch {
        #[arg(long, default_value = "data/raw")]
        out: PathBuf,
        /// use a Title 26 XML zip you already downloaded
        #[arg(long)]
        zip: Option<PathBuf>,
        /// release point label when using --zip, e.g. 119-154
        #[arg(long)]
        release_point: Option<String>,
    },
    /// Parse the USLM XML into hierarchy, chunks and references (JSON Lines)
    Parse {
        /// USLM XML file for Title 26, e.g. data/raw/xml/usc26.xml
        xml: PathBuf,
        #[arg(long, default_value = "data/build")]
        out: PathBuf,
        /// largest chunk in characters
        #[arg(long, default_value_t = parse::DEFAULT_MAX_CHARS)]
        max_chars: usize,
    },
    /// Extract audit facts (subdivisions, OLRC editorial flags, definitions, sunsets) into the build folder
    Audit {
        /// USLM XML file for Title 26
        xml: PathBuf,
        #[arg(long, default_value = "data/build")]
        out: PathBuf,
    },
    /// Parse the schema and every generated query with TypeDB's TypeQL parser (no server needed)
    Check {
        #[command(flatten)]
        g: GraphArgs,
        /// example read queries to parse as well
        #[arg(long, default_value = "queries/examples.tql")]
        examples: PathBuf,
    },
    /// Write the TypeQL files
    Emit {
        #[command(flatten)]
        g: GraphArgs,
        #[arg(long, default_value = "data/typeql")]
        out: PathBuf,
    },
    /// Load into a running TypeDB 3.x server
    Load {
        #[command(flatten)]
        g: GraphArgs,
        #[arg(long, default_value = "localhost:1729")]
        address: String,
        #[arg(long, default_value = "admin")]
        username: String,
        #[arg(long, default_value = "password")]
        password: String,
        #[arg(long, default_value = "usc26")]
        database: String,
        /// queries per write transaction
        #[arg(long, default_value_t = 500)]
        batch_size: usize,
        /// drop and recreate the database
        #[arg(long)]
        recreate: bool,
    },
    /// Run read queries against a running TypeDB server and print the answers
    Query {
        /// file of TypeQL read queries, e.g. queries/examples.tql
        file: Option<PathBuf>,
        /// a single query given inline instead of a file
        #[arg(long, short = 'q')]
        query: Option<String>,
        #[arg(long, default_value = "localhost:1729")]
        address: String,
        #[arg(long, default_value = "admin")]
        username: String,
        #[arg(long, default_value = "password")]
        password: String,
        #[arg(long, default_value = "usc26")]
        database: String,
        /// answers to print per query
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Fetch { out, zip, release_point } => fetch::run(&out, zip.as_deref(), release_point.as_deref()),
        Cmd::Parse { xml, out, max_chars } => {
            let stats = parse::parse(&xml, &out, max_chars)?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
            Ok(())
        }
        Cmd::Audit { xml, out } => {
            let stats = audit::run(&xml, &out)?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
            Ok(())
        }
        Cmd::Check { g, examples } => {
            load::check(&load::build_batches(&g.build, g.include_notes, g.skip_same_section)?, &g.schema, Some(&examples))
        }
        Cmd::Emit { g, out } => load::emit(&load::build_batches(&g.build, g.include_notes, g.skip_same_section)?, &g.schema, &out),
        Cmd::Load { g, address, username, password, database, batch_size, recreate } => {
            let batches = load::build_batches(&g.build, g.include_notes, g.skip_same_section)?;
            let o = load::LoadOptions { address: &address, username: &username, password: &password, database: &database, batch_size, recreate };
            load::load(&batches, &g.schema, &o).await
        }
        Cmd::Query { file, query, address, username, password, database, limit } => {
            let text = match (query, file) {
                (Some(q), _) => q,
                (None, Some(f)) => std::fs::read_to_string(f)?,
                (None, None) => anyhow::bail!("give a file of queries or --query"),
            };
            let o = load::LoadOptions { address: &address, username: &username, password: &password, database: &database, batch_size: 0, recreate: false };
            load::query(&o, &text, limit).await
        }
    }
}
