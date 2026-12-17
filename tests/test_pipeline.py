"""Tests on a synthetic USLM fixture. Run with: python -m unittest discover -s tests"""
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))

from usc_kg import cite, load, parse  # noqa: E402

FIXTURE = ROOT / "tests" / "fixtures" / "sample_usc26.xml"


def rows(path):
    with open(path, encoding="utf-8") as fh:
        return [json.loads(line) for line in fh if line.strip()]


class ParseHrefTests(unittest.TestCase):
    def test_section_with_pinpoint(self):
        r = parse.parse_href("/us/usc/t26/s401/k/2")
        self.assertEqual(r["target_id"], "/us/usc/t26/s401")
        self.assertEqual(r["target_type"], "section")
        self.assertEqual(r["pinpoint"], "(k)(2)")

    def test_other_title(self):
        r = parse.parse_href("/us/usc/t42/s1395")
        self.assertEqual((r["target_title"], r["target_type"]), ("42", "section"))

    def test_hierarchy_unit(self):
        r = parse.parse_href("/us/usc/t26/stA/ch1/schA")
        self.assertEqual((r["target_id"], r["target_type"]), ("/us/usc/t26/stA/ch1/schA", "subchapter"))

    def test_public_law_and_statute(self):
        self.assertEqual(parse.parse_href("/us/pl/115/97")["target_kind"], "public-law")
        self.assertEqual(parse.parse_href("/us/stat/131/2054")["target_kind"], "statute-at-large")


class PipelineTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = tempfile.TemporaryDirectory()
        cls.out = Path(cls.tmp.name)
        cls.stats = parse.parse(FIXTURE, cls.out, max_chars=160)
        cls.provisions = rows(cls.out / "provisions.jsonl")
        cls.sections = {s["identifier"]: s for s in rows(cls.out / "sections.jsonl")}
        cls.chunks = rows(cls.out / "chunks.jsonl")
        cls.refs = rows(cls.out / "references.jsonl")

    @classmethod
    def tearDownClass(cls):
        cls.tmp.cleanup()

    def test_hierarchy(self):
        kinds = [p["kind"] for p in self.provisions]
        self.assertEqual(kinds[:5], ["title", "subtitle", "chapter", "subchapter", "part"])
        self.assertEqual(set(self.sections), {"/us/usc/t26/s1", "/us/usc/t26/s2",
                                              "/us/usc/t26/s3", "/us/usc/t26/s4"})
        s1 = next(p for p in self.provisions if p["identifier"] == "/us/usc/t26/s1")
        self.assertEqual(s1["parent"], "/us/usc/t26/stA/ch1/schA/ptI")
        self.assertEqual(s1["citation"], "26 U.S.C. § 1")

    def test_quoted_section_in_notes_ignored(self):
        self.assertNotIn("/us/usc/t26/s777", self.sections)

    def test_text_excludes_notes_and_footnotes(self):
        t = self.sections["/us/usc/t26/s1"]["text"]
        self.assertIn("(a) General rule", t)
        self.assertIn("continuation text follows", t)
        self.assertNotIn("amendment note", t)
        self.assertNotIn("Sample footnote", t)
        # order: chapeau, paragraphs, continuation
        self.assertLess(t.index("(1) for sample"), t.index("continuation text"))

    def test_repealed_status(self):
        self.assertEqual(self.sections["/us/usc/t26/s3"]["status"], "repealed")

    def test_chunks_respect_limit_and_cover_text(self):
        for c in self.chunks:
            self.assertLessEqual(c["char_count"], 160, c["identifier"])
        s4 = [c for c in self.chunks if c["section"] == "/us/usc/t26/s4"]
        self.assertGreater(len(s4), 1)
        joined = " ".join(c["text"] for c in s4)
        for word in ["Alpha sentence one", "Bravo sentence three", "Charlie paragraph two"]:
            self.assertIn(word, joined)

    def test_references(self):
        text = [r for r in self.refs if r["context"] == "text"]
        notes = [r for r in self.refs if r["context"] == "note"]
        hrefs = {r["href"] for r in text}
        self.assertIn("/us/usc/t26/s401/k/2", hrefs)
        self.assertIn("/us/usc/t42/s1395", hrefs)
        self.assertNotIn("/us/usc/t26/s999", hrefs)  # toc
        self.assertEqual({r["href"] for r in notes}, {"/us/stat/68A/3", "/us/pl/99/514"})
        # each text ref is attributed to the chunk whose text contains it
        by_id = {c["identifier"]: c for c in self.chunks}
        for r in text:
            self.assertIn(r["ref_text"], by_id[r["citing"]]["text"])
        unresolved = {r["target_id"] for r in text if not r["resolved_in_corpus"]}
        self.assertEqual(unresolved, {"/us/usc/t26/s401", "/us/usc/t42/s1395", "/us/pl/115/97"})

    def test_typeql_generation(self):
        batches = dict(load.build_batches(self.out, include_notes=False))
        self.assertEqual(len(batches["10-provisions"]), len(self.provisions))
        stubs = "\n".join(batches["20-stubs"])
        self.assertIn('"/us/usc/t42/s1395"', stubs)
        self.assertIn('"42 U.S.C. § 1395"', stubs)
        self.assertIn("isa section", stubs)
        refs = batches["60-references"]
        # s1 chunk cites s2 twice (chapeau and continuation) -> one relation if same chunk
        self.assertTrue(all(q.startswith("match ") and q.endswith(";") for q in refs))
        ext = "\n".join(batches["50-external-authorities"])
        self.assertIn('"public-law"', ext)

    def test_string_escaping(self):
        self.assertEqual(load.q('say "hi" \\ there'), '"say \\"hi\\" \\\\ there"')


class PlainTextCitationTests(unittest.TestCase):
    """Title 26 cites itself in plain text; these are made-up sentences."""

    @classmethod
    def setUpClass(cls):
        provs = [{"identifier": "/us/usc/t26", "kind": "title", "num": "26", "parent": None,
                  "title_number": "26"},
                 {"identifier": "/us/usc/t26/stA", "kind": "subtitle", "num": "A",
                  "parent": "/us/usc/t26", "title_number": "26"},
                 {"identifier": "/us/usc/t26/stA/ch1", "kind": "chapter", "num": "1",
                  "parent": "/us/usc/t26/stA", "title_number": "26"},
                 {"identifier": "/us/usc/t26/stA/ch1/schA", "kind": "subchapter", "num": "A",
                  "parent": "/us/usc/t26/stA/ch1", "title_number": "26"},
                 {"identifier": "/us/usc/t26/stA/ch1/schB", "kind": "subchapter", "num": "B",
                  "parent": "/us/usc/t26/stA/ch1", "title_number": "26"}]
        for n in ["1", "2", "3", "4", "5", "401", "403", "408", "1400Z-2"]:
            provs.append({"identifier": f"/us/usc/t26/s{n}", "kind": "section", "num": n,
                          "parent": "/us/usc/t26/stA/ch1/schA", "title_number": "26"})
        cls.ix = cite.Index.build(provs)
        cls.ctx = cite.Context("/us/usc/t26/s4", "/us/usc/t26/s4/b/2",
                               ("b", "2"), ("subsection", "paragraph"))

    def cites(self, text):
        return [(r["target_id"].rsplit("/", 1)[-1], r["pinpoint"], r["scope"])
                for r in cite.extract(text, self.ctx, self.ix)]

    def test_section_with_pinpoint(self):
        self.assertEqual(self.cites("as defined in section 401(k)(2)."), [("s401", "(k)(2)", "title-26")])

    def test_list_and_range(self):
        got = self.cites("under sections 401(a), 403(a), and 408 and sections 1 through 3")
        self.assertEqual([g[0] for g in got], ["s401", "s403", "s408", "s1", "s2", "s3"])

    def test_other_act_skipped_and_other_title_kept(self):
        self.assertEqual(self.cites("section 1902 of the Social Security Act"), [])
        self.assertEqual(self.cites("section 5 or 6 (as the case may be) of the Peace Corps Act"), [])
        self.assertEqual(self.cites("section 1324 of title 31"), [("s1324", "", "other-title")])
        self.assertEqual(self.cites("section 500.20(s)(1) of title 29, Code of Federal Regulations"), [])

    def test_numbers_that_are_not_sections(self):
        self.assertEqual(self.cites("under section 4101, 4.3 cents per gallon"), [("s4101", "", "title-26")])

    def test_chains_and_relative(self):
        self.assertEqual(self.cites("subparagraph (F) of section 1(a)"), [("s1", "(a)(F)", "title-26")])
        self.assertEqual(self.cites("paragraph (3)"), [("s4", "(b)(3)", "same-section")])
        self.assertEqual(self.cites("subsection (c)(1) of this section"), [("s4", "(c)(1)", "same-section")])
        self.assertEqual(self.cites("subparagraph (A) or (B)"),
                         [("s4", "(b)(2)(A)", "same-section"), ("s4", "(b)(2)(B)", "same-section")])

    def test_dashed_section_number(self):
        self.assertEqual(self.cites("section 1400Z\u20132(a)"), [("s1400Z-2", "(a)", "title-26")])

    def test_hierarchy(self):
        self.assertEqual(self.cites("for purposes of this chapter"), [("ch1", "", "title-26")])
        self.assertEqual(self.cites("subchapter B of chapter 1"), [("schB", "", "title-26")])
        self.assertEqual(self.cites("subchapter B"), [("schB", "", "title-26")])
        self.assertEqual(self.cites("part A of title XVIII of the Social Security Act"), [])

    def test_text_inside_links_is_not_double_counted(self):
        self.assertEqual(self.cites(f"section 7545 of {cite.MASK}"), [])


if __name__ == "__main__":
    unittest.main()
