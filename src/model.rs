//! Records written to and read from the build folder (JSON Lines).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Provision {
    pub identifier: String,
    pub kind: String,
    pub num: String,
    pub heading: String,
    pub parent: Option<String>,
    pub status: String,
    pub order: u64,
    pub citation: String,
    pub title_number: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Section {
    pub identifier: String,
    pub num: String,
    pub heading: String,
    pub citation: String,
    pub status: String,
    pub parent: Option<String>,
    pub text: String,
    pub source_credit: String,
    pub chunk_count: u64,
    pub char_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Chunk {
    pub identifier: String,
    pub section: String,
    pub ordinal: u64,
    pub citation: String,
    pub context_header: String,
    pub start_unit: String,
    pub end_unit: String,
    pub text: String,
    pub char_count: u64,
}

/// One citation. `method` is "href" (OLRC link markup) or "text" (read from plain text).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Ref {
    #[serde(default)]
    pub citing: String,
    #[serde(default)]
    pub citing_kind: String,
    pub href: String,
    pub ref_text: String,
    pub source_unit: String,
    pub context: String,
    pub method: String,
    pub scope: Option<String>,
    pub target_kind: String,
    pub target_id: String,
    pub target_type: String,
    pub target_title: Option<String>,
    pub pinpoint: String,
    #[serde(default)]
    pub resolved_in_corpus: bool,
}
