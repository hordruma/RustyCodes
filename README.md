# US tax code knowledge graph

Title 26 of the United States Code (the Internal Revenue Code), fetched from the
official source, split section by section into retrieval-sized chunks, and turned
into a TypeDB knowledge graph of its structure and cross-references.

## Source

- Publisher: Office of the Law Revision Counsel (OLRC), U.S. House of Representatives
- Page: https://uscode.house.gov/download/download.shtml
- Format: USLM XML, Title 26, at the current release point
- The exact URL, release point, fetch time (UTC) and SHA-256 of the zip are written
  to `data/raw/SOURCE.json` by `fetch.py`. That file is the record of which version
  of the code this repo holds.

**Status:** not fetched yet. This session's network settings block both
uscode.house.gov and govinfo.gov, so `data/raw/` is empty. The pipeline was built
and tested on a small synthetic fixture (`tests/fixtures/sample_usc26.xml`, made-up
words in the USLM structure).

## Layout

```
src/usc_kg/fetch.py     download + unpack Title 26 USLM XML, write SOURCE.json
src/usc_kg/parse.py     hierarchy, section text, chunks, cross-references -> JSONL
src/usc_kg/load.py      JSONL -> TypeQL; emit .tql files and/or load into TypeDB
schema/schema.tql       TypeDB 3.x schema (the ontology)
queries/examples.tql    example read queries
tests/                  unit tests on the synthetic fixture
data/raw/               fetched zip + XML (not committed)
data/build/             parsed JSONL + stats.json (not committed)
data/typeql/            generated .tql (not committed)
```

## Run it

Python 3.10+. Parsing uses only the standard library; loading needs the official
TypeDB driver (`pip install -r requirements.txt`).

```bash
export PYTHONPATH=src

# 1. Fetch (or: python -m usc_kg.fetch --zip ~/Downloads/xml_usc26@119-XX.zip)
python -m usc_kg.fetch

# 2. Parse and chunk (chunks are at most 6,000 characters by default)
python -m usc_kg.parse data/raw/xml/usc26.xml --out data/build

# 3a. Write TypeQL files to inspect
python -m usc_kg.load --emit data/typeql

# 3b. Load into a running TypeDB 3.x server (default admin/password on localhost:1729)
python -m usc_kg.load --load --database usc26 --recreate
#     add --include-notes to also load references found in amendment and other notes

# Tests
python -m unittest discover -s tests
```

## What the parser does

- **Hierarchy:** title, subtitle, chapter, subchapter, part, subpart and section,
  each keyed by its USLM identifier (for example `/us/usc/t26/s401`) with number,
  heading, status (such as `repealed`) and parent.
- **Section text:** the operative text only, laid out with one line per
  subdivision, indented by depth: `(a) ...`, `  (1) ...`, `    (A) ...`. Statutory
  and editorial notes, footnotes, tables of contents and quoted amendment text are
  left out. The source credit is kept separately.
- **Chunks:** a section that fits within the limit is one chunk. A longer one is
  split at subsection boundaries, then paragraph boundaries and so on down; only a
  single unit that is still too long is split between sentences. Each chunk carries
  a header like `26 U.S.C. § 401. Qualified pension, profit-sharing, and stock bonus
  plans` and the first and last unit it covers.
- **References:** every `<ref href=...>` the OLRC marked up. Each is attributed to
  the chunk it sits in and the subdivision it sits in, and classified by target:
  - US Code section or larger unit, in Title 26 or another title (pinpoints such as
    `(k)(2)` kept as an attribute);
  - public law, Statutes at Large, named act, CFR, Federal Register, other.
  References inside notes are extracted with context `note` and are only loaded
  with `--include-notes`.
- **Limits:** citations the OLRC did not mark up as links (plain text such as
  "this section" or "such subparagraph") are not extracted. Relative references
  like "this section" are not resolved.

## The ontology (schema/schema.tql)

| Type | Kind | Holds |
|---|---|---|
| `provision` (abstract) | entity | identifier (key), num, heading, citation, status, title-number, sort-order, is-stub |
| `title`, `subtitle`, `chapter`, `subchapter`, `part`, `subpart`, `section` | entity, sub provision | section also: body-text, source-credit, char-count |
| `chunk` | entity | identifier (key), ordinal, citation, context-header, start/end unit, body-text |
| `external-authority` | entity | identifier (href), authority-kind (public-law, statute-at-large, ...) |
| `containment` | relation | container, member (the hierarchy) |
| `chunking` | relation | section, chunk |
| `reference` | relation | citing (chunk, or section for notes), cited (provision or external-authority); href, ref-text, pinpoint, ref-context, source-unit, occurrences |

Provisions cited from other titles (for example 42 U.S.C. § 1395) and Title 26
provisions cited but absent from the file are added as stubs (`is-stub true`) so
every reference has a target.

## Outputs of a parse

`data/build/stats.json` gives the counts: provisions by kind, sections by status,
chunks, references (in text and in notes, by target kind, to Title 26 and to other
titles), distinct section-to-section links and the 25 most-cited sections.
