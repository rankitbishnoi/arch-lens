#!/usr/bin/env python3
"""Fails when a relative Markdown link in a root *.md file or docs/ points at a missing file.

Run from the repository root (`make check-docs` does).
"""

import pathlib
import re
import sys

LINK = re.compile(r"\]\(([^)#:]+\.md)(?:#[^)]*)?\)")

# The same files the key search in `make check-docs` reads: no dotfiles, no git-ignored notes.
pages = [
    page
    for page in [*sorted(pathlib.Path(".").glob("[!.]*.md")), *sorted(pathlib.Path("docs").rglob("*.md"))]
    if not page.name.endswith(".local.md")
]
bad = [
    f"{page}: {target}"
    for page in pages
    for target in LINK.findall(page.read_text(encoding="utf-8"))
    if not (page.parent / target).exists()
]
print("\n".join(bad) or "all relative .md links resolve")
sys.exit(1 if bad else 0)
