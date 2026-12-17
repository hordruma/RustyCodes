"""Tests on a synthetic USLM fixture. Run with: python -m unittest discover -s tests"""
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "src"))

from usc_kg import load, parse  # noqa: E402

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


if __name__ == "__main__":
    unittest.main()
