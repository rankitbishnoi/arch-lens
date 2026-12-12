#!/usr/bin/env python3
"""Fails when a relative Markdown link in README.md or docs/ points at a file that is missing.

Run from the repository root (`make check-docs` does).
"""

import pathlib
import re
import sys

LINK = re.compile(r"\]\(([^)#:]+\.md)(?:#[^)]*)?\)")

pages = [pathlib.Path("README.md"), *sorted(pathlib.Path("docs").rglob("*.md"))]
bad = [
    f"{page}: {target}"
    for page in pages
    for target in LINK.findall(page.read_text(encoding="utf-8"))
    if not (page.parent / target).exists()
]
print("\n".join(bad) or "all relative .md links resolve")
sys.exit(1 if bad else 0)
