#!/usr/bin/env python3
"""Compares the knowledge-base copies of the design pages with docs/design/.

The design pages are kept twice: as Markdown under docs/design/ and as pages in the project's
knowledge base. This script reads a folder of page exports and reports every passage where a
page's text differs from its repository copy. Both sides are normalised first, so formatting
does not count: whitespace, Markdown and HTML markup, link syntax, list and table syntax,
emphasis, and curly quotes are folded away. Words, numbers, code text and punctuation count.

Usage, from the repository root:

    python3 scripts/kb-compare.py EXPORT_DIR [--only 01,09]

EXPORT_DIR holds one file per page. A file is matched to docs/design/NN-*.md by the two digits
its name starts with (after an optional "p"), such as "01.html", "p09.json" or
"03 · Extraction and Accuracy.md". Accepted forms:

- .md: a Markdown export of the page;
- .html: the page body as HTML;
- .json: a saved page record with a "description_html" field (optionally under "result");
- .txt: the page's plain text.

Every design page needs an export unless --only names a subset. Exit status: 0 when every page
compared matches, 1 when any differs or is missing, 2 on a usage error.
"""

import argparse
import html
import html.parser
import json
import pathlib
import re
import sys
import difflib

DESIGN = pathlib.Path("docs/design")
QUOTES = str.maketrans({"“": '"', "”": '"', "‘": "'", "’": "'", " ": " "})
BLOCK_TAGS = {
    "p", "li", "td", "th", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "br", "div",
    "blockquote", "ul", "ol", "table", "thead", "tbody", "hr",
}


def markdown_words(text):
    """Words of a Markdown document with its markup removed. Code keeps its text exactly."""
    out = []
    in_fence = False
    for line in text.splitlines():
        if line.lstrip().startswith("```"):
            in_fence = not in_fence
            continue
        if in_fence:
            out.append(line)
            continue
        if re.fullmatch(r"\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*", line):
            continue  # table separator row
        line = re.sub(r"^\s*#{1,6}\s+", "", line)
        line = re.sub(r"^\s*(>\s?)+", "", line)
        line = re.sub(r"^\s*([-*+]|\d+[.)])\s+", "", line)
        if line.lstrip().startswith("|"):
            line = re.sub(r"(?<!\\)\|", " ", line)
        out.append(markdown_inline(line))
    return words("\n".join(out))


def markdown_inline(line):
    """One line of Markdown with inline markup removed; code spans are kept verbatim."""
    line = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", line)  # links and images: keep the text
    parts = re.split(r"(`+)(.+?)\1", line)
    text = []
    for i, part in enumerate(parts):
        kind = i % 3
        if kind == 1:
            continue  # the backtick run around a code span
        if kind == 2:
            text.append(part.strip() if part.strip() else part)
            continue
        part = re.sub(r"<(https?://[^>]+)>", r"\1", part)  # autolinks
        part = re.sub(r"\\([\\`*_{}\[\]()#+\-.!|<>~])", r"\1", part)  # escapes
        part = part.replace("**", "").replace("__", "").replace("~~", "")
        part = re.sub(r"(?<![\w*])\*(?=\S)(.+?)(?<=\S)\*(?![\w*])", r"\1", part)
        part = re.sub(r"(?<![\w])_(?=\S)(.+?)(?<=\S)_(?![\w])", r"\1", part)
        text.append(part)
    return "".join(text)


class _Text(html.parser.HTMLParser):
    def __init__(self):
        super().__init__(convert_charrefs=True)
        self.chunks = []

    def handle_starttag(self, tag, attrs):
        if tag in BLOCK_TAGS:
            self.chunks.append(" ")

    def handle_endtag(self, tag):
        if tag in BLOCK_TAGS:
            self.chunks.append(" ")

    def handle_data(self, data):
        self.chunks.append(data)


def html_words(text):
    parser = _Text()
    parser.feed(text)
    parser.close()
    return words("".join(parser.chunks))


def words(text):
    return html.unescape(text).translate(QUOTES).split()


def page_words(path):
    raw = path.read_text(encoding="utf-8")
    suffix = path.suffix.lower()
    if suffix == ".json":
        record = json.loads(raw)
        record = record.get("result", record)
        return html_words(record["description_html"])
    if suffix == ".html":
        return html_words(raw)
    if suffix == ".md":
        return markdown_words(raw)
    return words(raw)


def exports(folder):
    found = {}
    for path in sorted(folder.iterdir()):
        match = re.match(r"p?(\d\d)\b", path.name)
        if match and path.suffix.lower() in {".md", ".html", ".json", ".txt"}:
            if match.group(1) in found:
                sys.exit(f"two exports for page {match.group(1)}: {found[match.group(1)].name}, {path.name}")
            found[match.group(1)] = path
    return found


def compare(repo, page):
    """The passages where `page` differs from `repo`, each with a little context."""
    matcher = difflib.SequenceMatcher(None, repo, page, autojunk=False)
    hunks = []
    for op, a1, a2, b1, b2 in matcher.get_opcodes():
        if op == "equal":
            continue
        before = " ".join(repo[max(0, a1 - 6):a1])
        hunks.append(
            f"  after \"...{before}\"\n"
            f"    repo: {' '.join(repo[a1:a2]) or '(nothing)'}\n"
            f"    page: {' '.join(page[b1:b2]) or '(nothing)'}"
        )
    return hunks


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("export_dir", type=pathlib.Path)
    parser.add_argument("--only", help="comma-separated page numbers, such as 01,09")
    args = parser.parse_args()
    if not args.export_dir.is_dir():
        parser.error(f"not a folder: {args.export_dir}")

    pages = {p.name[:2]: p for p in sorted(DESIGN.glob("[0-9][0-9]-*.md"))}
    if args.only:
        wanted = [n.strip().zfill(2) for n in args.only.split(",")]
        unknown = [n for n in wanted if n not in pages]
        if unknown:
            parser.error(f"no design page numbered {', '.join(unknown)}")
        pages = {n: pages[n] for n in wanted}
    found = exports(args.export_dir)

    failed = 0
    for number, doc in pages.items():
        if number not in found:
            print(f"{number} {doc.name}: MISSING (no export in {args.export_dir})")
            failed += 1
            continue
        hunks = compare(markdown_words(doc.read_text(encoding="utf-8")), page_words(found[number]))
        if hunks:
            print(f"{number} {doc.name}: {len(hunks)} difference(s) against {found[number].name}")
            print("\n".join(hunks))
            failed += 1
        else:
            print(f"{number} {doc.name}: same as {found[number].name}")
    print(f"{len(pages) - failed} of {len(pages)} pages match")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
