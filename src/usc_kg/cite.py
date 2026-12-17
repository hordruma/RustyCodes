"""Find citations written as plain text in Title 26.

The OLRC marks up citations to other laws as <ref href=...> links, but nearly all
of Title 26's references to itself ("section 401(k)(2)", "this chapter",
"subparagraph (B)") are plain text. This module finds those and resolves them to
USLM identifiers.

What it recognizes:
  section 401(k)(2) / sections 401(a), 403(a), and 408 / sections 56 through 59
  ... of this title / of the Internal Revenue Code of 1986   -> Title 26
  ... of title 31                                             -> another title
  ... of the Social Security Act (or any other act)           -> skipped
  subsection (b) of section 501 / paragraph (2) of subsection (b)
  subsection (b), paragraph (2) ...                           -> same section
  chapter 1 / subchapter A of chapter 1 / part II / this chapter
"""
from __future__ import annotations

import re
from dataclasses import dataclass, field

MASK = "\u27e6R\u27e7"  # stands in for text already inside a <ref> link

SUB_LEVEL = {"subsection": 1, "paragraph": 2, "subparagraph": 3, "clause": 4,
             "subclause": 5, "item": 6, "subitem": 7, "subsubitem": 8}
HIER_KINDS = ["subtitle", "chapter", "subchapter", "part", "subpart"]

SEC_NUM = r"\d+[A-Za-z]{0,3}(?:[-\u2013]\d+[A-Za-z]?)?(?!\d)(?!\.\d)"
PIN = r"(?:\([A-Za-z0-9]{1,6}\))*"
SEC_ITEM = rf"{SEC_NUM}{PIN}"
LIST_SEP = r"(?:,\s*(?:and\s+|or\s+)?|\s+(?:and|or|and/or)\s+|\s+through\s+)"
SEC_LIST = rf"{SEC_ITEM}(?:{LIST_SEP}{SEC_ITEM})*"
SUB_KIND = r"(?:subsection|paragraph|subparagraph|clause|subclause|item|subitem|subsubitem)"
SUB_ONE = rf"{SUB_KIND}\s+\([A-Za-z0-9]{{1,6}}\){PIN}"
SUB_PLURAL = (r"(subsection|paragraph|subparagraph|clause|subclause|item|subitem)s?\s+"
              r"(\([A-Za-z0-9]{1,6}\)" + PIN + r"(?:" + LIST_SEP + r"\([A-Za-z0-9]{1,6}\)" + PIN + r")+)")
HIER_NUM = r"(?:\d+[A-Z]?|[A-Z]{1,4})"
HIER_ONE = rf"(?:[Ss]ubtitle|[Cc]hapter|[Ss]ubchapter|[Pp]art|[Ss]ubpart)\s+{HIER_NUM}\b"

RE_SECTION = re.compile(
    rf"\b(?P<chain>(?:{SUB_ONE}\s+of\s+)*)[Ss]ections?\s+(?P<list>{SEC_LIST})")
RE_SUB_OF_THIS = re.compile(rf"\b(?P<chain>(?:{SUB_ONE}\s+of\s+)*{SUB_ONE})\s+of\s+this\s+section\b")
RE_SUB_CHAIN = re.compile(rf"\b(?P<chain>{SUB_ONE}(?:\s+of\s+{SUB_ONE})*)")
RE_SUB_PLURAL = re.compile(rf"\b{SUB_PLURAL}")
RE_HIER = re.compile(rf"\b(?P<chain>{HIER_ONE}(?:\s+of\s+{HIER_ONE})*)")
RE_THIS_HIER = re.compile(r"\bthis\s+(subtitle|chapter|subchapter|part|subpart)\b")

_PAREN = r"(?:\s*\([^()]{0,60}\))?"   # e.g. "(as the case may be)" before "of ..."
RE_TAIL_T26 = re.compile(rf"^{_PAREN}\s+of\s+(?:this\s+title|the\s+Internal\s+Revenue\s+Code\s+of\s+1986)\b")
RE_TAIL_CFR = re.compile(rf"^{_PAREN}\s+of\s+title\s+\d+,?\s+Code\s+of\s+Federal\s+Regulations")
RE_TAIL_TITLE = re.compile(rf"^{_PAREN}\s+of\s+title\s+(\d+)\b")
RE_TAIL_OTHER = re.compile(rf"^{_PAREN}\s+of\s+(?!this\s+title)\S")  # any other "of ..." = another law


def norm_num(n: str) -> str:
    return n.replace("\u2013", "-").replace("\u2014", "-")


@dataclass
class Index:
    """Lookups over the parsed Title 26 hierarchy."""
    sections: dict[str, str] = field(default_factory=dict)        # num -> identifier
    section_order: list[str] = field(default_factory=list)        # identifiers in order
    children: dict[tuple, str] = field(default_factory=dict)      # (parent, kind, num) -> id
    top: dict[tuple, str] = field(default_factory=dict)           # (kind, num) -> id, first seen
    parent: dict[str, str] = field(default_factory=dict)
    kind: dict[str, str] = field(default_factory=dict)

    @classmethod
    def build(cls, provisions: list[dict]) -> "Index":
        ix = cls()
        for p in provisions:
            ident, kind, num = p["identifier"], p["kind"], norm_num(p["num"])
            ix.kind[ident] = kind
            if p["parent"]:
                ix.parent[ident] = p["parent"]
                ix.children.setdefault((p["parent"], kind, num), ident)
            ix.top.setdefault((kind, num), ident)
            if kind == "section" and p.get("title_number") == "26":
                ix.sections.setdefault(num, ident)
                ix.section_order.append(ident)
        return ix

    def ancestors(self, ident: str) -> dict[str, str]:
        out = {}
        cur = self.parent.get(ident)
        while cur:
            out.setdefault(self.kind.get(cur, ""), cur)
            cur = self.parent.get(cur)
        return out


@dataclass
class Context:
    section_id: str
    source_unit: str
    source_path: tuple[str, ...]   # subdivision nums from the section down
    source_kinds: tuple[str, ...]  # their element names


def _pin_from_chain(chain: str) -> list[tuple[str, list[str]]]:
    """'paragraph (2)(B) of subsection (b) of ' -> [('subsection',['b']), ('paragraph',['2','B'])]"""
    units = re.findall(rf"({SUB_KIND})\s+((?:\([A-Za-z0-9]{{1,6}}\))+)", chain)
    return [(k, re.findall(r"\(([^)]+)\)", p)) for k, p in reversed(units)]


def _pin_str(parts) -> str:
    return "".join(f"({p})" for p in parts)


def _flat(units) -> list[str]:
    return [p for _, parts in units for p in parts]


def _relative_pin(units: list[tuple[str, list[str]]], ctx: Context) -> str:
    """Complete a pinpoint from where the citation sits: 'paragraph (2)' written
    inside subsection (b) means (b)(2)."""
    if not units:
        return ""
    top_level = SUB_LEVEL[units[0][0]]
    prefix = [num for num, kind in zip(ctx.source_path, ctx.source_kinds)
              if SUB_LEVEL.get(kind, 99) < top_level]
    return _pin_str(prefix + _flat(units))


def _target(ident: str, title: str, typ: str, pin: str, text: str, ctx: Context, scope: str) -> dict:
    href = ident + "".join("/" + p for p in re.findall(r"\(([^)]+)\)", pin))
    return {"href": href, "ref_text": text, "source_unit": ctx.source_unit, "context": "text",
            "method": "text", "scope": scope, "target_kind": "usc", "target_id": ident,
            "target_type": typ, "target_title": title, "pinpoint": pin}


def _overlaps(span, taken) -> bool:
    return any(span[0] < e and s < span[1] for s, e in taken)


def extract(masked: str, ctx: Context, ix: Index) -> list[dict]:
    out: list[dict] = []
    taken: list[tuple[int, int]] = []

    # 1. section citations, with any "subsection (b) of" chain in front
    for m in RE_SECTION.finditer(masked):
        lst, lst_start = m.group("list"), m.start("list")
        items = list(re.finditer(rf"({SEC_NUM})({PIN})", lst))
        seps = [lst[x.end():y.start()] for x, y in zip(items, items[1:])]
        # "section 4101, 4 cents": keep comma-joined items only when a later
        # "and", "or" or "through" shows that this really is a list
        keep = len(items)
        conj = [i for i, sp in enumerate(seps) if re.search(r"\b(and|or|through)\b", sp)]
        last_conj = conj[-1] if conj else -1
        for i, sp in enumerate(seps):
            if i > last_conj:
                keep = i + 1
                break
        items = items[:keep]
        end = lst_start + items[-1].end()
        tail = masked[end:end + 160]
        title, extra = "26", ""
        if (t := RE_TAIL_T26.match(tail)):
            extra = t.group(0)
        elif RE_TAIL_CFR.match(tail):
            taken.append((m.start(), end))
            continue
        elif (t := RE_TAIL_TITLE.match(tail)):
            title, extra = t.group(1), t.group(0)
        elif RE_TAIL_OTHER.match(tail):
            taken.append((m.start(), end))  # a section of some other Act: not ours
            continue
        span = (m.start(), end + len(extra))
        text = masked[span[0]:span[1]]
        if MASK in text:
            continue
        taken.append(span)
        chain_units = _pin_from_chain(m.group("chain"))
        nums: list[tuple[str, str]] = []
        for i, it in enumerate(items):
            num, pin = norm_num(it.group(1)), it.group(2)
            if i > 0 and "through" in seps[i - 1] and title == "26" and nums:
                x, y = ix.sections.get(nums[-1][0]), ix.sections.get(num)
                if x and y:
                    ia, ib = ix.section_order.index(x), ix.section_order.index(y)
                    if 0 < ib - ia <= 200:
                        for sid in ix.section_order[ia + 1:ib]:
                            nums.append((sid.rsplit("/s", 1)[-1], ""))
            nums.append((num, pin))
        for j, (num, pin) in enumerate(nums):
            if j == 0 and chain_units:
                pin = pin + _pin_str(_flat(chain_units))
            if title == "26":
                ident = ix.sections.get(num, f"/us/usc/t26/s{num}")
                scope = "same-section" if ident == ctx.section_id else "title-26"
            else:
                ident, scope = f"/us/usc/t{title}/s{num}", "other-title"
            out.append(_target(ident, title, "section", pin, text, ctx, scope))

    # 2. "subsection (b) of this section"
    for m in RE_SUB_OF_THIS.finditer(masked):
        if _overlaps(m.span(), taken):
            continue
        taken.append(m.span())
        units = _pin_from_chain(m.group("chain"))
        out.append(_target(ctx.section_id, "26", "section", _relative_pin(units, ctx),
                           m.group(0), ctx, "same-section"))

    # 3. bare subdivision chains and plural lists inside the same section
    for m in RE_SUB_PLURAL.finditer(masked):
        if _overlaps(m.span(), taken):
            continue
        tail = masked[m.end():m.end() + 120]
        taken.append(m.span())
        if RE_TAIL_OTHER.match(tail):
            continue
        kind = m.group(1)
        for p in re.findall(rf"\([A-Za-z0-9]{{1,6}}\){PIN}", m.group(2)):
            parts = re.findall(r"\(([^)]+)\)", p)
            pin = _relative_pin([(kind, parts)], ctx)
            out.append(_target(ctx.section_id, "26", "section", pin, m.group(0), ctx, "same-section"))
    for m in RE_SUB_CHAIN.finditer(masked):
        if _overlaps(m.span(), taken):
            continue
        tail = masked[m.end():m.end() + 120]
        taken.append(m.span())
        # "paragraph (2) of such section", "... of the Social Security Act": not resolvable here
        if RE_TAIL_OTHER.match(tail) or RE_TAIL_T26.match(tail):
            continue
        units = _pin_from_chain(m.group("chain"))
        out.append(_target(ctx.section_id, "26", "section", _relative_pin(units, ctx),
                           m.group(0), ctx, "same-section"))

    # 4. "this chapter", "this subchapter" ...
    anc = ix.ancestors(ctx.section_id)
    for m in RE_THIS_HIER.finditer(masked):
        if _overlaps(m.span(), taken):
            continue
        kind = m.group(1)
        if kind in anc:
            taken.append(m.span())
            out.append(_target(anc[kind], "26", kind, "", m.group(0), ctx, "title-26"))

    # 5. "chapter 1", "subchapter A of chapter 1", "part II" ...
    for m in RE_HIER.finditer(masked):
        if _overlaps(m.span(), taken):
            continue
        tail = masked[m.end():m.end() + 120]
        units = re.findall(rf"(subtitle|chapter|subchapter|part|subpart)\s+({HIER_NUM})\b",
                           m.group("chain"), flags=re.I)
        units = [(k.lower(), n) for k, n in reversed(units)]  # outermost first
        title, extra = "26", ""
        if (t := RE_TAIL_T26.match(tail)):
            extra = t.group(0)
        elif (t := RE_TAIL_TITLE.match(tail)):
            title, extra = t.group(1), t.group(0)
        elif RE_TAIL_OTHER.match(tail):
            taken.append(m.span())
            continue
        text = masked[m.start():m.end() + len(extra)]
        taken.append((m.start(), m.end() + len(extra)))
        kind0, num0 = units[0]
        if title != "26":
            if len(units) == 1 and kind0 == "chapter":
                ident = f"/us/usc/t{title}/ch{num0}"
                out.append(_target(ident, title, "chapter", "", text, ctx, "other-title"))
            continue
        # find the outermost unit: by number at top level, else within this section's ancestors
        cur = None
        if kind0 in ("subtitle", "chapter"):
            cur = ix.top.get((kind0, num0))
        else:
            outer_kind = HIER_KINDS[HIER_KINDS.index(kind0) - 1]
            for ok in [outer_kind] + HIER_KINDS[:HIER_KINDS.index(outer_kind)][::-1]:
                if ok in anc:
                    cur = ix.children.get((anc[ok], kind0, num0))
                    if cur:
                        break
        for kind, num in units[1:]:
            if not cur:
                break
            cur = ix.children.get((cur, kind, num))
        if cur:
            out.append(_target(cur, "26", ix.kind[cur], "", text, ctx, "title-26"))
    return out
