#!/usr/bin/env python3
"""Compares the knowledge-base copies of the design pages with docs/design/.

The design pages are kept twice: as Markdown under docs/design/ and as pages in the project's
knowledge base. This script reads a folder of page exports and reports every passage where a
page's text differs from its repository copy. Both sides are normalised first, so formatting
does not count: whitespace, Markdown and HTML markup, link syntax, list and table syntax,
emphasis, and curly quotes are folded away. Words, numbers, code text and punctuation count.

Usage, from anywhere:

    python3 scripts/kb-compare.py EXPORT_DIR [--only 01,09]

EXPORT_DIR holds one file per page. A file is matched to docs/design/NN-*.md by the two digits
its name starts with (after an optional "p"), such as "01.html", "p09.json" or
"03 · Extraction and Accuracy.md". Accepted forms:

- .md: a Markdown export of the page;
- .html: the page body as HTML;
- .json: a saved page record with a "description_html" field (optionally under "result");
- .txt: the page's plain text.

Every design page needs an export unless --only names a subset, and every file in the folder
must be an export of a design page. Exit status: 0 when every page compared matches; 1 when any
differs, is missing or cannot be read, or a file matches no design page; 2 on a usage error.
"""

import argparse
import difflib
import html
import html.parser
import json
import pathlib
import re
import sys

DESIGN = pathlib.Path(__file__).resolve().parent.parent / "docs" / "design"
SUFFIXES = {".md", ".html", ".json", ".txt"}
QUOTES = str.maketrans({"“": '"', "”": '"', "‘": "'", "’": "'", " ": " "})
BLOCK_TAGS = {
    "p", "li", "td", "th", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "pre", "br", "div",
    "blockquote", "ul", "ol", "table", "thead", "tbody", "hr",
}
TABLE_RULE = re.compile(r"\s*\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)*\|?\s*")
BULLET = re.compile(r"^\s*[-*+]\s+")
NUMBERED = re.compile(r"^\s*\d+[.)]\s+")
# A backslash escape: the backslash goes and the character stays.
ESCAPE = re.compile(r"\\([\\`*_{}\[\]()#+\-.!|<>~])")


class UsageError(Exception):
    pass


def markdown_words(text):
    """Words of a Markdown document with its markup removed. Code keeps its text exactly."""
    out = []
    in_fence = False
    block_start = True  # a list may start here: after a blank line, a list item or a block
    in_list = False  # inside a list item, where the next number starts the next item
    after_blank = False
    for line in text.splitlines():
        if line.lstrip().startswith("```"):
            in_fence = not in_fence
            block_start = True
            continue
        if in_fence:
            out.append(line)
            continue
        if not line.strip():
            block_start = after_blank = True
            continue
        if after_blank and not line[:1].isspace() and not BULLET.match(line) and not NUMBERED.match(line):
            in_list = False
        after_blank = False
        if TABLE_RULE.fullmatch(line):
            continue
        heading = re.match(r"^\s*#{1,6}\s+", line)
        if heading:
            line = line[heading.end():]
        line = re.sub(r"^\s*(>\s?)+", "", line)
        item = BULLET.match(line) or (NUMBERED.match(line) if block_start or in_list else None)
        if item:
            line = line[item.end():]
            in_list = True
        row = line.lstrip().startswith("|")
        block_start = bool(heading or item or row)
        out.append(markdown_inline(line, table_row=row))
    return words("\n".join(out))


def markdown_inline(line, table_row=False):
    """One line of Markdown with inline markup removed. Code spans are kept verbatim."""
    codes = []

    def keep(match):
        span = match.group(2)
        codes.append(span.strip() if span.strip() else span)
        return f"\x00{len(codes) - 1}\x00"

    line = re.sub(r"(?<![\\`])(`+)(?!`)(.+?)(?<!`)\1(?!`)", keep, line)
    if table_row:
        line = re.sub(r"(?<!\\)\|", " ", line)
    line = re.sub(r"!?\[([^\]]*)\]\([^)]*\)", r"\1", line)  # links and images: keep the text
    line = re.sub(r"<(https?://[^>]+)>", r"\1", line)  # autolinks
    for mark in (r"\*\*", "__", "~~"):
        line = re.sub(rf"(?<!\\){mark}(?=\S)(.+?)(?<=[^\s\\]){mark}", r"\1", line)
    line = re.sub(r"(?<![\w*\\])\*(?=[^\s*])(.+?)(?<=[^\s\\*])\*(?![\w*])", r"\1", line)
    line = re.sub(r"(?<![\w\\])_(?=[^\s_])(.+?)(?<=[^\s\\_])_(?!\w)", r"\1", line)
    line = ESCAPE.sub(r"\1", html.unescape(line))
    return re.sub(r"\x00(\d+)\x00", lambda m: codes[int(m.group(1))], line)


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
    """Words of an HTML body. The parser decodes each entity once, and only once."""
    parser = _Text()
    parser.feed(text)
    parser.close()
    return words("".join(parser.chunks))


def words(text):
    return text.translate(QUOTES).split()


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
    """Export files by page number, and the files that are not page exports."""
    found, stray = {}, []
    for path in sorted(folder.iterdir()):
        if path.name.startswith(".") or path.is_dir():
            continue
        match = re.match(r"p?(\d\d)(?!\d)", path.name)
        if not match or path.suffix.lower() not in SUFFIXES:
            stray.append(path.name)
            continue
        number = match.group(1)
        if number in found:
            raise UsageError(f"two exports for page {number}: {found[number].name}, {path.name}")
        found[number] = path
    return found, stray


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


def run(export_dir, only=None, design=DESIGN, out=print):
    """Compares the exports with the design pages; returns the exit status."""
    every = {p.name[:2]: p for p in sorted(design.glob("[0-9][0-9]-*.md"))}
    if not every:
        raise UsageError(f"no design pages in {design}")
    pages = every
    if only is not None:
        wanted = [n.strip() for n in only.split(",")]
        if not all(re.fullmatch(r"\d{1,2}", n) for n in wanted):
            raise UsageError(f"--only takes page numbers separated by commas, not {only!r}")
        wanted = [n.zfill(2) for n in wanted]
        unknown = [n for n in wanted if n not in every]
        if unknown:
            raise UsageError(f"no design page numbered {', '.join(unknown)}")
        pages = {n: every[n] for n in wanted}
    found, stray = exports(export_dir)

    problems = 0
    for name in stray:
        out(f"{name}: not a page export (expected a name starting NN and .md, .html, .json or .txt)")
        problems += 1
    for number in sorted(set(found) - set(every)):
        out(f"{found[number].name}: no design page numbered {number}")
        problems += 1
    matching = 0
    for number, doc in pages.items():
        if number not in found:
            out(f"{number} {doc.name}: MISSING (no export in {export_dir})")
            continue
        try:
            page = page_words(found[number])
        except (ValueError, KeyError, TypeError, AttributeError) as err:
            out(f"{number} {doc.name}: cannot read {found[number].name}: {err!r}")
            continue
        hunks = compare(markdown_words(doc.read_text(encoding="utf-8")), page)
        if hunks:
            out(f"{number} {doc.name}: {len(hunks)} difference(s) against {found[number].name}")
            out("\n".join(hunks))
        else:
            out(f"{number} {doc.name}: same as {found[number].name}")
            matching += 1
    out(f"{matching} of {len(pages)} pages match")
    return 0 if matching == len(pages) and not problems else 1


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("export_dir", type=pathlib.Path)
    parser.add_argument("--only", help="comma-separated page numbers, such as 01,09")
    args = parser.parse_args(argv)
    if not args.export_dir.is_dir():
        parser.error(f"not a folder: {args.export_dir}")
    try:
        return run(args.export_dir, args.only)
    except UsageError as err:
        parser.error(str(err))


if __name__ == "__main__":
    sys.exit(main())
