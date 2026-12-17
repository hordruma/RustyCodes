"""Parse a USLM XML file of US Code Title 26 into hierarchy, chunks and references.

Outputs (JSON Lines, one record per line) in the build folder:

  provisions.jsonl   every structural unit: title, subtitle, chapter, subchapter,
                     part, subpart and section, with its parent
  sections.jsonl     each section with its full operative text
  chunks.jsonl       each section split into retrieval-sized chunks
  references.jsonl   every <ref href=...> cross-reference, attributed to the
                     chunk (operative text) or section (notes) it appears in
  stats.json         counts

Statutory and editorial notes (amendment history, effective dates etc.) are kept
out of the operative text. References found in them are still extracted, with
context "note", so they can be loaded or ignored separately.
"""
from __future__ import annotations

import argparse
import json
import re
import xml.etree.ElementTree as ET
from collections import Counter
from dataclasses import dataclass, field
from pathlib import Path

from . import cite

USLM_NS = "http://xml.house.gov/schemas/uslm/1.0"

# Big units above the section.
HIERARCHY = ["title", "subtitle", "chapter", "subchapter", "part", "subpart", "division", "subdivision"]
# Units below the section.
SUBDIVISIONS = {"subsection", "paragraph", "subparagraph", "clause", "subclause",
                "item", "subitem", "subsubitem"}
# Elements never treated as operative text.
NON_OPERATIVE = {"notes", "note", "sourceCredit", "toc", "meta", "layout"}

DEFAULT_MAX_CHARS = 6000


def local(tag: str) -> str:
    return tag.rsplit("}", 1)[-1] if "}" in tag else tag


def norm(s: str) -> str:
    return re.sub(r"\s+", " ", s or "").strip()


def text_of(el: ET.Element) -> str:
    return norm("".join(el.itertext()))


def child(el: ET.Element, name: str) -> ET.Element | None:
    for c in el:
        if local(c.tag) == name:
            return c
    return None


def num_of(el: ET.Element) -> str:
    n = child(el, "num")
    if n is None:
        return ""
    return (n.get("value") or text_of(n)).strip()


def num_label(el: ET.Element) -> str:
    n = child(el, "num")
    return text_of(n) if n is not None else ""


def heading_of(el: ET.Element) -> str:
    h = child(el, "heading")
    return text_of(h).rstrip(" .—-") if h is not None else ""


# --------------------------------------------------------------------------
# Reference targets
# --------------------------------------------------------------------------
_UNIT_PREFIXES = [("sch", "subchapter"), ("spt", "subpart"), ("st", "subtitle"),
                  ("ch", "chapter"), ("pt", "part"), ("d", "division")]


def parse_href(href: str) -> dict:
    """Classify a USLM href and work out what it points at.

    /us/usc/t26/s401/k/2  -> section /us/usc/t26/s401, pinpoint (k)(2)
    /us/usc/t42/ch7       -> chapter /us/usc/t42/ch7
    /us/pl/115/97         -> public law
    /us/stat/131/2054     -> Statutes at Large
    """
    href = href.strip()
    m = re.match(r"^/us/usc/t([0-9A-Za-z]+)(/.*)?$", href)
    if m:
        title = m.group(1)
        segs = [s for s in (m.group(2) or "").split("/") if s]
        ident = f"/us/usc/t{title}"
        unit_type = "title"
        rest: list[str] = []
        for i, seg in enumerate(segs):
            if re.match(r"^s\d", seg):
                ident += "/" + seg
                unit_type = "section"
                rest = segs[i + 1:]
                break
            for prefix, kind in _UNIT_PREFIXES:
                if seg.startswith(prefix) and len(seg) > len(prefix):
                    ident += "/" + seg
                    unit_type = kind
                    break
            else:
                rest = segs[i:]
                break
        pin = "".join(f"({p})" for p in rest) if unit_type == "section" else "/".join(rest)
        return {"target_kind": "usc", "target_id": ident, "target_type": unit_type,
                "target_title": title, "pinpoint": pin}
    for pat, kind in [(r"^/us/pl/", "public-law"), (r"^/us/stat/", "statute-at-large"),
                      (r"^/us/act/", "act"), (r"^/us/cfr/", "cfr"), (r"^/us/fr/", "federal-register")]:
        if re.match(pat, href):
            return {"target_kind": kind, "target_id": href.rstrip("/"), "target_type": kind,
                    "target_title": None, "pinpoint": ""}
    return {"target_kind": "other", "target_id": href, "target_type": "other",
            "target_title": None, "pinpoint": ""}


# --------------------------------------------------------------------------
# Section body -> atoms (lines) -> chunks
# --------------------------------------------------------------------------
@dataclass
class Atom:
    path: tuple[str, ...]      # subdivision identifiers from the section down
    depth: int
    text: str
    refs: list[dict] = field(default_factory=list)
    masked: str = ""           # text with <ref> links blanked, for plain-text citation search
    kinds: tuple[str, ...] = ()  # element names along path


def _collect_refs(el: ET.Element, unit_id: str, context: str) -> list[dict]:
    out = []
    for r in el.iter():
        if local(r.tag) == "ref" and r.get("href"):
            out.append({"href": r.get("href"), "ref_text": text_of(r),
                        "source_unit": unit_id, "context": context})
    return out


def _segment_text(el: ET.Element) -> tuple[str, str]:
    """Text of a content element, leaving out inline notes and footnotes.
    Returns (text, masked) where masked has each <ref href> link replaced by a marker."""
    parts: list[str] = []
    masked: list[str] = []

    def add(t):
        parts.append(t)
        masked.append(t)

    def walk(e: ET.Element):
        name = local(e.tag)
        if name in NON_OPERATIVE:
            if e.tail and e is not el:
                add(e.tail)
            return
        if name == "ref" and not e.get("href") and ("footnoteRef" in (e.get("class") or "")
                                                     or e.get("idref")):
            if e.tail and e is not el:  # footnote marker: drop the number, keep what follows
                add(e.tail)
            return
        if name == "ref" and e.get("href"):
            t = "".join(e.itertext())
            parts.append(t)
            masked.append(f" {cite.MASK} ")
        else:
            if e.text:
                add(e.text)
            for c in e:
                walk(c)
        if e.tail and e is not el:
            add(e.tail)

    walk(el)
    return norm("".join(parts)), norm("".join(masked))


def _segment_refs(el: ET.Element, unit_id: str) -> list[dict]:
    out = []

    def walk(e: ET.Element):
        if local(e.tag) in NON_OPERATIVE:
            return
        if local(e.tag) == "ref" and e.get("href"):
            out.append({"href": e.get("href"), "ref_text": text_of(e),
                        "source_unit": unit_id, "context": "text"})
        for c in e:
            walk(c)

    walk(el)
    return out


def body_atoms(el: ET.Element, path: tuple[str, ...], depth: int,
               kinds: tuple[str, ...] = ()) -> list[Atom]:
    atoms: list[Atom] = []
    unit_id = path[-1] if path else el.get("identifier", "")
    if depth > 0:  # a subdivision: emit its label line
        label = " ".join(x for x in [num_label(el), heading_of(el)] if x)
        if label:
            atoms.append(Atom(path, depth, label, masked=label, kinds=kinds))
    for c in el:
        name = local(c.tag)
        if name in ("num", "heading") or name in NON_OPERATIVE:
            continue
        if name in SUBDIVISIONS:
            cid = c.get("identifier") or f"{unit_id}/{num_of(c)}"
            atoms.extend(body_atoms(c, path + (cid,), depth + 1, kinds + (name,)))
        else:
            t, mk = _segment_text(c)
            if t:
                atoms.append(Atom(path, depth, t, _segment_refs(c, unit_id), mk, kinds))
    # a unit with no heading starts its first line with its number: "(1) for sample filers ..."
    if depth > 0 and not heading_of(el) and len(atoms) > 1 and atoms[0].path == path \
            and atoms[1].path == path and not atoms[0].refs:
        first, second = atoms[0], atoms[1]
        atoms[:2] = [Atom(path, depth, f"{first.text} {second.text}", second.refs,
                          f"{first.masked} {second.masked}", kinds)]
    return atoms


def _render(atoms: list[Atom]) -> str:
    return "\n".join(("  " * max(a.depth - 1, 0)) + a.text for a in atoms)


def _size(atoms: list[Atom]) -> int:
    return sum(len(a.text) + 1 + 2 * max(a.depth - 1, 0) for a in atoms)


def _split_long_atom(a: Atom, max_chars: int) -> list[list[Atom]]:
    sentences = re.split(r"(?<=[.;:])\s+", a.text)
    pieces, cur = [], ""
    for s in sentences:
        while len(s) > max_chars:  # pathological: no sentence breaks
            if cur:
                pieces.append(cur)
                cur = ""
            pieces.append(s[:max_chars])
            s = s[max_chars:]
        if cur and len(cur) + 1 + len(s) > max_chars:
            pieces.append(cur)
            cur = s
        else:
            cur = (cur + " " + s).strip()
    if cur:
        pieces.append(cur)
    out, remaining = [], list(a.refs)
    for p in pieces:
        mine = [r for r in remaining if r["ref_text"] and r["ref_text"] in p]
        remaining = [r for r in remaining if r not in mine]
        out.append([Atom(a.path, a.depth, p, mine, "", a.kinds)])
    if remaining:  # refs whose text we could not place go with the first piece
        out[0][0].refs.extend(remaining)
    return out


def split_atoms(atoms: list[Atom], max_chars: int, level: int = 0) -> list[list[Atom]]:
    """Pack atoms into chunks no longer than max_chars, breaking at unit
    boundaries: first between subsections, then paragraphs, and so on."""
    if _size(atoms) <= max_chars:
        return [atoms]
    # group consecutive atoms by their unit at this level
    groups: list[list[Atom]] = []
    key_prev = object()
    for a in atoms:
        key = a.path[level] if len(a.path) > level else ("own", id(a))
        if groups and key == key_prev and not isinstance(key, tuple):
            groups[-1].append(a)
        else:
            groups.append([a])
        key_prev = key
    if len(groups) == 1:
        g = groups[0]
        if len(g) == 1:
            return _split_long_atom(g[0], max_chars)
        if all(len(a.path) <= level + 1 for a in g):
            # no deeper structure: pack line by line
            groups = [[a] for a in g]
        else:
            return split_atoms(g, max_chars, level + 1)
    chunks: list[list[Atom]] = []
    cur: list[Atom] = []
    for g in groups:
        if _size(g) > max_chars:
            if cur:
                chunks.append(cur)
                cur = []
            chunks.extend(split_atoms(g, max_chars, level + 1))
        elif cur and _size(cur) + _size(g) > max_chars:
            chunks.append(cur)
            cur = list(g)
        else:
            cur.extend(g)
    if cur:
        chunks.append(cur)
    return chunks


# --------------------------------------------------------------------------
# Walk the hierarchy
# --------------------------------------------------------------------------
def walk_hierarchy(root: ET.Element):
    """Yield (element, kind, parent_identifier) for units down to sections,
    ignoring anything quoted inside notes or amendments."""
    def rec(el: ET.Element, parent: str | None):
        for c in el:
            name = local(c.tag)
            if name in NON_OPERATIVE or name == "quotedContent":
                continue
            if name in HIERARCHY or name == "section":
                yield c, name, parent
                if name != "section":
                    yield from rec(c, c.get("identifier") or parent)
            else:
                yield from rec(c, parent)
    yield from rec(root, None)


def parse(xml_path: Path, out_dir: Path, max_chars: int = DEFAULT_MAX_CHARS) -> dict:
    tree = ET.parse(xml_path)
    root = tree.getroot()
    out_dir.mkdir(parents=True, exist_ok=True)

    provisions, sections, chunks, refs = [], [], [], []
    order = 0
    units = list(walk_hierarchy(root))
    for el, kind, parent in units:
        order += 1
        num = num_of(el)
        ident = el.get("identifier") or (f"{parent}/{kind}{num}" if parent else f"/{kind}{num}")
        m = re.match(r"^/us/usc/t([0-9A-Za-z]+)", ident)
        title_no = m.group(1) if m else None
        heading = heading_of(el)
        status = el.get("status") or ""
        citation = (f"{title_no} U.S.C. § {num}" if kind == "section"
                    else f"{title_no} U.S.C. {kind} {num}".strip())
        provisions.append({"identifier": ident, "kind": kind, "num": num, "heading": heading,
                           "parent": parent, "status": status, "order": order,
                           "citation": citation, "title_number": title_no})

    index = cite.Index.build(provisions)
    for (el, kind, parent), prov in zip(units, provisions):
        if kind != "section":
            continue
        ident, num, heading, status, citation = (prov["identifier"], prov["num"], prov["heading"],
                                                 prov["status"], prov["citation"])

        atoms = body_atoms(el, (), 0)
        for a in atoms:
            for r in a.refs:
                r["method"] = "href"
            if a.masked:
                ctx = cite.Context(ident, a.path[-1] if a.path else ident,
                                   tuple(x.rsplit("/", 1)[-1] for x in a.path), a.kinds)
                a.refs.extend(cite.extract(a.masked, ctx, index))
        text = _render(atoms)
        sc = el.find(f"{{{USLM_NS}}}sourceCredit")
        if sc is None:
            sc = child(el, "sourceCredit")
        header = f"{citation}. {heading}".strip()

        sec_chunks = split_atoms(atoms, max_chars) if atoms else []
        for i, ch_atoms in enumerate(sec_chunks, start=1):
            cid = f"{ident}#c{i}"
            units = [a.path[0] if a.path else ident for a in ch_atoms]
            chunks.append({
                "identifier": cid, "section": ident, "ordinal": i, "citation": citation,
                "context_header": header,
                "start_unit": units[0], "end_unit": units[-1],
                "text": _render(ch_atoms), "char_count": len(_render(ch_atoms)),
            })
            for a in ch_atoms:
                for r in a.refs:
                    if r.get("method") == "text":
                        refs.append({"citing": cid, "citing_kind": "chunk", **r})
                    else:
                        refs.append({"citing": cid, "citing_kind": "chunk", **r,
                                     **parse_href(r["href"])})

        # references inside notes: attribute them to the section itself
        for c in el:
            if local(c.tag) in ("notes", "note", "sourceCredit"):
                for r in _collect_refs(c, ident, "note"):
                    refs.append({"citing": ident, "citing_kind": "section", "method": "href",
                                 **r, **parse_href(r["href"])})

        sections.append({"identifier": ident, "num": num, "heading": heading, "citation": citation,
                         "status": status, "parent": parent, "text": text,
                         "source_credit": text_of(sc) if sc is not None else "",
                         "chunk_count": len(sec_chunks), "char_count": len(text)})

    known = {p["identifier"] for p in provisions}
    chunk_section = {c["identifier"]: c["section"] for c in chunks}
    for r in refs:
        r["resolved_in_corpus"] = r["target_id"] in known
        if "scope" not in r:
            if r["target_kind"] != "usc":
                r["scope"] = "external"
            elif r["target_title"] != "26":
                r["scope"] = "other-title"
            elif chunk_section.get(r["citing"], r["citing"]) == r["target_id"]:
                r["scope"] = "same-section"
            else:
                r["scope"] = "title-26"

    def dump(name, rows):
        with open(out_dir / name, "w", encoding="utf-8") as fh:
            for row in rows:
                fh.write(json.dumps(row, ensure_ascii=False) + "\n")

    dump("provisions.jsonl", provisions)
    dump("sections.jsonl", sections)
    dump("chunks.jsonl", chunks)
    dump("references.jsonl", refs)

    text_refs = [r for r in refs if r["context"] == "text"]
    s2s = {(chunk_section[r["citing"]], r["target_id"])
           for r in text_refs if r["target_type"] == "section" and r["scope"] != "same-section"}
    in_t26 = {(a, b) for a, b in s2s if b.startswith("/us/usc/t26/")}
    stats = {
        "source_file": xml_path.name,
        "max_chunk_chars": max_chars,
        "provisions_by_kind": dict(Counter(p["kind"] for p in provisions)),
        "sections": len(sections),
        "sections_by_status": dict(Counter(s["status"] or "current" for s in sections)),
        "chunks": len(chunks),
        "references_total": len(refs),
        "references_in_text": len(text_refs),
        "references_in_notes": len(refs) - len(text_refs),
        "text_references_by_method": dict(Counter(r["method"] for r in text_refs)),
        "text_references_by_scope": dict(Counter(r["scope"] for r in text_refs)),
        "text_references_by_target_kind": dict(Counter(r["target_kind"] for r in text_refs)),
        "text_references_unresolved_in_title_26": sum(1 for r in text_refs if r["target_title"] == "26"
                                                      and not r["resolved_in_corpus"]),
        "distinct_section_to_section_links": len(s2s),
        "distinct_section_to_section_links_within_title_26": len(in_t26),
        "most_cited_title_26_sections": [
            {"section": t, "citing_sections": n}
            for t, n in Counter(t for _, t in in_t26).most_common(25)
        ],
    }
    (out_dir / "stats.json").write_text(json.dumps(stats, indent=2) + "\n")
    return stats


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("xml", help="USLM XML file for Title 26, e.g. data/raw/xml/usc26.xml")
    ap.add_argument("--out", default="data/build")
    ap.add_argument("--max-chars", type=int, default=DEFAULT_MAX_CHARS,
                    help=f"largest chunk in characters (default {DEFAULT_MAX_CHARS})")
    args = ap.parse_args(argv)
    stats = parse(Path(args.xml), Path(args.out), args.max_chars)
    print(json.dumps(stats, indent=2))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
