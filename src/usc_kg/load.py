"""Turn the parsed JSONL into TypeQL and load it into TypeDB 3.x.

  python -m usc_kg.load --emit data/typeql            # write .tql files only
  python -m usc_kg.load --load --database usc26       # load into a running server

Loading order: schema, provisions (with stubs for cited-but-absent provisions),
containment, chunks and chunking, external authorities, references.
"""
from __future__ import annotations

import argparse
import json
import sys
from collections import OrderedDict
from pathlib import Path
from typing import Iterable, Iterator

PROVISION_KINDS = {"title", "subtitle", "chapter", "subchapter", "part", "subpart",
                   "division", "subdivision", "section"}


def q(s: str) -> str:
    """TypeQL string literal."""
    return '"' + str(s).replace("\\", "\\\\").replace('"', '\\"') + '"'


def read_jsonl(path: Path) -> Iterator[dict]:
    with open(path, encoding="utf-8") as fh:
        for line in fh:
            if line.strip():
                yield json.loads(line)


def has(attr: str, value, kind: str = "str") -> str:
    if value is None or value == "":
        return ""
    if kind == "int":
        return f", has {attr} {int(value)}"
    if kind == "bool":
        return f", has {attr} {'true' if value else 'false'}"
    return f", has {attr} {q(value)}"


# ------------------------------------------------------------------ builders
def provision_inserts(provisions: list[dict], sections: dict[str, dict]) -> Iterator[str]:
    for p in provisions:
        s = sections.get(p["identifier"], {})
        body = ""
        if p["kind"] == "section":
            body = (has("body-text", s.get("text")) + has("source-credit", s.get("source_credit"))
                    + has("char-count", s.get("char_count"), "int"))
        yield (f"insert $p isa {p['kind']}, has identifier {q(p['identifier'])}"
               + has("num", p["num"]) + has("heading", p["heading"]) + has("citation", p["citation"])
               + has("status", p["status"]) + has("title-number", p["title_number"])
               + has("sort-order", p["order"], "int") + has("is-stub", False, "bool") + body + ";")


def stub_inserts(refs: list[dict], known: set[str]) -> Iterator[str]:
    seen = set()
    for r in refs:
        if r["target_kind"] != "usc" or r["target_id"] in known or r["target_id"] in seen:
            continue
        seen.add(r["target_id"])
        kind = r["target_type"] if r["target_type"] in PROVISION_KINDS else "section"
        num = r["target_id"].rsplit("/", 1)[-1]
        num = num[1:] if kind == "section" and num.startswith("s") else num
        cit = (f"{r['target_title']} U.S.C. § {num}" if kind == "section"
               else f"{r['target_title']} U.S.C. {kind} {num}")
        yield (f"insert $p isa {kind}, has identifier {q(r['target_id'])}, has citation {q(cit)}"
               + has("title-number", r["target_title"]) + has("is-stub", True, "bool") + ";")


def containment_inserts(provisions: list[dict]) -> Iterator[str]:
    for p in provisions:
        if p["parent"]:
            yield (f"match $c isa provision, has identifier {q(p['parent'])}; "
                   f"$m isa provision, has identifier {q(p['identifier'])}; "
                   f"insert $r isa containment, links (container: $c, member: $m);")


def chunk_inserts(chunks: list[dict]) -> Iterator[str]:
    for c in chunks:
        yield (f"match $s isa section, has identifier {q(c['section'])}; "
               f"insert $c isa chunk, has identifier {q(c['identifier'])}"
               + has("ordinal", c["ordinal"], "int") + has("citation", c["citation"])
               + has("context-header", c["context_header"]) + has("start-unit", c["start_unit"])
               + has("end-unit", c["end_unit"]) + has("body-text", c["text"])
               + has("char-count", c["char_count"], "int") + "; "
               + "$r isa chunking, links (section: $s, chunk: $c);")


def external_inserts(refs: list[dict]) -> Iterator[str]:
    seen = set()
    for r in refs:
        if r["target_kind"] == "usc" or r["target_id"] in seen:
            continue
        seen.add(r["target_id"])
        yield (f"insert $a isa external-authority, has identifier {q(r['target_id'])}, "
               f"has authority-kind {q(r['target_kind'])};")


def dedupe_refs(refs: Iterable[dict]) -> list[dict]:
    """One relation per (citing, target, pinpoint, context); count repeats."""
    merged: "OrderedDict[tuple, dict]" = OrderedDict()
    for r in refs:
        key = (r["citing"], r["target_id"], r["pinpoint"], r["context"])
        if key in merged:
            merged[key]["occurrences"] += 1
        else:
            merged[key] = {**r, "occurrences": 1}
    return list(merged.values())


def reference_inserts(refs: list[dict]) -> Iterator[str]:
    for r in refs:
        citing_type = "chunk" if r["citing_kind"] == "chunk" else "section"
        cited_type = "provision" if r["target_kind"] == "usc" else "external-authority"
        yield (f"match $a isa {citing_type}, has identifier {q(r['citing'])}; "
               f"$b isa {cited_type}, has identifier {q(r['target_id'])}; "
               f"insert $r isa reference, links (citing: $a, cited: $b)"
               + has("href", r["href"]) + has("ref-text", r["ref_text"]) + has("pinpoint", r["pinpoint"])
               + has("ref-context", r["context"]) + has("source-unit", r["source_unit"])
               + has("occurrences", r["occurrences"], "int") + has("ref-method", r.get("method"))
               + has("ref-scope", r.get("scope")) + ";")


def build_batches(build: Path, include_notes: bool,
                  skip_same_section: bool = False) -> list[tuple[str, list[str]]]:
    provisions = list(read_jsonl(build / "provisions.jsonl"))
    sections = {s["identifier"]: s for s in read_jsonl(build / "sections.jsonl")}
    chunks = list(read_jsonl(build / "chunks.jsonl"))
    refs = [r for r in read_jsonl(build / "references.jsonl")
            if (include_notes or r["context"] == "text")
            and not (skip_same_section and r.get("scope") == "same-section")]
    refs = dedupe_refs(refs)
    known = {p["identifier"] for p in provisions}
    return [
        ("10-provisions", list(provision_inserts(provisions, sections))),
        ("20-stubs", list(stub_inserts(refs, known))),
        ("30-containment", list(containment_inserts(provisions))),
        ("40-chunks", list(chunk_inserts(chunks))),
        ("50-external-authorities", list(external_inserts(refs))),
        ("60-references", list(reference_inserts(refs))),
    ]


# ------------------------------------------------------------------ outputs
def emit(batches, schema_path: Path, out: Path) -> None:
    out.mkdir(parents=True, exist_ok=True)
    (out / "00-schema.tql").write_text(schema_path.read_text(encoding="utf-8"), encoding="utf-8")
    for name, queries in batches:
        with open(out / f"{name}.tql", "w", encoding="utf-8") as fh:
            for query in queries:
                fh.write(query + "\n\n")
        print(f"{name}: {len(queries)} queries")


def load(batches, schema_path: Path, address: str, username: str, password: str,
         database: str, batch_size: int, recreate: bool) -> None:
    from typedb.driver import (Credentials, DriverOptions, DriverTlsConfig, TransactionType,
                               TypeDB)

    with TypeDB.driver(address, Credentials(username, password),
                       DriverOptions(DriverTlsConfig.disabled())) as driver:
        if driver.databases.contains(database):
            if not recreate:
                sys.exit(f"database {database!r} exists; pass --recreate to replace it")
            driver.databases.get(database).delete()
        driver.databases.create(database)

        with driver.transaction(database, TransactionType.SCHEMA) as tx:
            tx.query(schema_path.read_text(encoding="utf-8")).resolve()
            tx.commit()
        print("schema loaded")

        for name, queries in batches:
            for start in range(0, len(queries), batch_size):
                with driver.transaction(database, TransactionType.WRITE) as tx:
                    promises = [tx.query(query) for query in queries[start:start + batch_size]]
                    for p in promises:
                        p.resolve()
                    tx.commit()
            print(f"{name}: {len(queries)} loaded")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--build", default="data/build")
    ap.add_argument("--schema", default="schema/schema.tql")
    ap.add_argument("--emit", metavar="DIR", help="write TypeQL files here")
    ap.add_argument("--load", action="store_true", help="load into a running TypeDB server")
    ap.add_argument("--skip-same-section", action="store_true",
                    help="leave out citations from a section to its own subdivisions")
    ap.add_argument("--include-notes", action="store_true",
                    help="also load references found in statutory/editorial notes")
    ap.add_argument("--address", default="localhost:1729")
    ap.add_argument("--username", default="admin")
    ap.add_argument("--password", default="password")
    ap.add_argument("--database", default="usc26")
    ap.add_argument("--batch-size", type=int, default=500)
    ap.add_argument("--recreate", action="store_true", help="drop and recreate the database")
    args = ap.parse_args(argv)
    if not (args.emit or args.load):
        ap.error("choose --emit DIR and/or --load")

    batches = build_batches(Path(args.build), args.include_notes, args.skip_same_section)
    if args.emit:
        emit(batches, Path(args.schema), Path(args.emit))
    if args.load:
        load(batches, Path(args.schema), args.address, args.username, args.password,
             args.database, args.batch_size, args.recreate)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
