#!/usr/bin/env python3
"""Tests for kb-compare.py: what its normalisation folds away, what it keeps, and its exit status.

Run with `python3 scripts/test_kb_compare.py` (`make check-docs` does).
"""

import importlib.util
import json
import pathlib
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True
_SPEC = importlib.util.spec_from_file_location(
    "kb_compare", pathlib.Path(__file__).resolve().parent / "kb-compare.py"
)
kb = importlib.util.module_from_spec(_SPEC)
_SPEC.loader.exec_module(kb)

# (name, repository Markdown, page HTML, same?)
CASES = [
    ("plain text", "Hello world.", "<p>Hello world.</p>", True),
    ("a changed word", "Hello world.", "<p>Hello there.</p>", False),
    ("bold", "**Decided:** MIT", "<p><strong>Decided:</strong> MIT</p>", True),
    ("bold around code", "**`a` and `b`**", "<p><strong><code>a</code> and <code>b</code></strong></p>", True),
    ("italics", "*found* and _custom_", "<p><em>found</em> and <em>custom</em></p>", True),
    ("strike", "~~O1~~", "<p><s>O1</s></p>", True),
    ("a glob in code", "`services/articles/**`", "<p><code>services/articles/**</code></p>", True),
    ("a glob that lost its stars", "`services/articles/**`", "<p><code>services/articles/</code></p>", False),
    ("an entity, decoded once", "`#<init>(A)`", "<p><code>#&lt;init&gt;(A)</code></p>", True),
    ("an entity, escaped twice", "`Outer$<k>Name`", "<p><code>Outer$&amp;lt;k&amp;gt;Name</code></p>", False),
    ("an entity in Markdown prose", "a &lt; b", "<p>a &lt; b</p>", True),
    ("an entity in Markdown code stays literal", "`&lt;`", "<p><code>&amp;lt;</code></p>", True),
    ("escaped stars are kept", r"\*\*kwargs", "<p>**kwargs</p>", True),
    ("escaped stars are not dropped", r"\*\*kwargs", "<p>kwargs</p>", False),
    ("escaped underscores are kept", r"\_x\_", "<p>_x_</p>", True),
    ("a link keeps its text", "see [the guide](guide.md).", '<p>see <a href="#">the guide</a>.</p>', True),
    ("a link around code", "[`tools/bench`](../../tools/bench/README.md)", '<p><a href="#"><code>tools/bench</code></a></p>', True),
    ("brackets inside code", "`a[i](j)`", "<p><code>a[i](j)</code></p>", True),
    ("brackets inside code are not a link", "`a[i](j)`", "<p><code>ai</code></p>", False),
    ("a wrapped line starting with a number", "Released in\n2026. Then more.", "<p>Released in 2026. Then more.</p>", True),
    ("a numbered list", "1. one\n2. two", "<ol><li><p>one</p></li><li><p>two</p></li></ol>", True),
    ("a numbered list with wrapped items", "1. one\n   more\n2. two\n   more", "<ol><li>one more</li><li>two more</li></ol>", True),
    ("a paragraph after a list keeps its number", "- item\n\nIn\n2026. Then.", "<ul><li>item</li></ul><p>In 2026. Then.</p>", True),
    ("a bullet list", "- one\n  - two", "<ul><li>one<ul><li>two</li></ul></li></ul>", True),
    ("a table", "| a | b |\n|---|---|\n| c | `d` |", "<table><tr><th>a</th><th>b</th></tr><tr><td>c</td><td><code>d</code></td></tr></table>", True),
    ("a table cell that changed", "| a | b |\n|---|---|\n| c | d |", "<table><tr><th>a</th><th>b</th></tr><tr><td>c</td><td>e</td></tr></table>", False),
    ("a heading", "## Node IDs", "<h2>Node IDs</h2>", True),
    ("a blockquote", "> Status: agreed", "<blockquote><p>Status: agreed</p></blockquote>", True),
    ("curly quotes", 'say "x" and \'y\'', "<p>say “x” and ‘y’</p>", True),
    ("a non-breaking space", "a b", "<p>a b</p>", True),
    ("snake case outside code", "wal_autocheckpoint is_set", "<p>wal_autocheckpoint is_set</p>", True),
    ("a footnote marker", "Exact¹", "<p>Exact</p>", False),
    ("a fenced block", "```text\n<a> **b**\n```", "<pre><code>&lt;a&gt; **b**</code></pre>", True),
    ("a fenced block that changed", "```text\n<a> **b**\n```", "<pre><code>&lt;a&gt; b</code></pre>", False),
    ("an added paragraph", "One.", "<p>One.</p><p>Two.</p>", False),
]


class Normalisation(unittest.TestCase):
    def test_cases(self):
        for name, md, page, same in CASES:
            with self.subTest(name):
                repo_words = kb.markdown_words(md)
                page_words = kb.html_words(page)
                self.assertEqual(
                    repo_words == page_words, same, f"repo {repo_words!r} page {page_words!r}"
                )


class Run(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        root = pathlib.Path(self.tmp.name)
        self.design = root / "design"
        self.exports = root / "exports"
        self.design.mkdir()
        self.exports.mkdir()
        (self.design / "00-overview.md").write_text("# Overview\n\nHello **world**.\n", encoding="utf-8")
        (self.design / "01-decision-log.md").write_text("# Log\n\n| # | Q |\n|---|---|\n| 1 | Who |\n", encoding="utf-8")
        self.lines = []

    def tearDown(self):
        self.tmp.cleanup()

    def put(self, name, text):
        (self.exports / name).write_text(text, encoding="utf-8")

    def run_it(self, only=None):
        self.lines = []
        return kb.run(self.exports, only, design=self.design, out=self.lines.append)

    def put_matching(self):
        self.put("00.html", "<h1>Overview</h1><p>Hello <strong>world</strong>.</p>")
        self.put("p01.json", json.dumps({"result": {"description_html": "<h1>Log</h1><table><tr><th>#</th><th>Q</th></tr><tr><td>1</td><td>Who</td></tr></table>"}}))

    def test_all_matching_exits_0(self):
        self.put_matching()
        self.assertEqual(self.run_it(), 0)
        self.assertEqual(self.lines[-1], "2 of 2 pages match")

    def test_markdown_and_text_exports(self):
        self.put("00 · Overview.md", "# Overview\n\nHello world.\n")
        self.put("01.txt", "Log\n#\nQ\n1\nWho")
        self.assertEqual(self.run_it(), 0)

    def test_a_difference_exits_1(self):
        self.put_matching()
        self.put("00.html", "<h1>Overview</h1><p>Hello there.</p>")
        self.assertEqual(self.run_it(), 1)
        self.assertIn("00 00-overview.md: 1 difference(s) against 00.html", self.lines)

    def test_a_missing_page_exits_1(self):
        self.put("00.html", "<h1>Overview</h1><p>Hello world.</p>")
        self.assertEqual(self.run_it(), 1)
        self.assertTrue(any("MISSING" in line for line in self.lines))

    def test_only_limits_the_pages(self):
        self.put("00.html", "<h1>Overview</h1><p>Hello world.</p>")
        self.assertEqual(self.run_it("0"), 0)

    def test_an_export_with_no_design_page_exits_1(self):
        self.put_matching()
        self.put("12.html", "<p>Only in the knowledge base.</p>")
        self.assertEqual(self.run_it(), 1)
        self.assertIn("12.html: no design page numbered 12", self.lines)

    def test_a_file_that_is_not_an_export_exits_1(self):
        self.put_matching()
        self.put("notes.txt", "scratch")
        self.assertEqual(self.run_it(), 1)

    def test_an_unreadable_export_exits_1(self):
        self.put_matching()
        self.put("p01.json", "{not json")
        self.assertEqual(self.run_it(), 1)
        self.assertTrue(any("cannot read p01.json" in line for line in self.lines))

    def test_usage_errors(self):
        self.put_matching()
        for only in ("01,", "x", "07"):
            with self.subTest(only=only), self.assertRaises(kb.UsageError):
                self.run_it(only)
        self.put("p00.txt", "Overview Hello world.")
        with self.assertRaises(kb.UsageError):
            self.run_it()

    def test_no_design_pages_is_a_usage_error(self):
        empty = pathlib.Path(self.tmp.name) / "empty"
        empty.mkdir()
        with self.assertRaises(kb.UsageError):
            kb.run(self.exports, design=empty, out=self.lines.append)

    def test_finds_the_design_pages_from_any_folder(self):
        self.assertTrue(kb.DESIGN.is_absolute())
        self.assertTrue(any(kb.DESIGN.glob("01-*.md")))


if __name__ == "__main__":
    unittest.main()
