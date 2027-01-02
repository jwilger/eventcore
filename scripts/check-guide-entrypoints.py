#!/usr/bin/env python3
"""Check package READMEs and links into the rendered guide. Run after mdbook build."""

import posixpath
import re
import sys
import tomllib
from pathlib import Path
from urllib.parse import urlsplit

SITE = "https://jwilger.github.io/eventcore/"
BOOK = Path("target/book")
GUIDE_LINK = re.compile(re.escape(SITE) + r"[^\s)`>]*")


def destinations(text):
    """Inline destinations and reference definitions in Markdown and Rustdoc."""
    for match in re.finditer(
        r"(?:\]\(\s*|^\s*(?://[/!]\s*)?\[[^\]\n]+\]:\s*)<?([^\s)>]+)",
        text,
        re.MULTILINE,
    ):
        yield match[1]


def main():
    problems = []
    sources = [Path("README.md"), Path("AGENTS.md"), Path("CONTRIBUTING.md")]
    for member in tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["members"]:
        crate = Path(member)
        sources.extend((crate / "src").rglob("*.rs"))
        readme = crate / "README.md"
        if readme.is_file():
            sources.append(readme)
        package = tomllib.loads((crate / "Cargo.toml").read_text())["package"]
        if package.get("publish") is False:
            continue
        if package.get("readme") != "README.md" or not readme.is_file():
            problems.append(f"{crate}: declare and provide README.md")
            continue
        for link in destinations(readme.read_text()):
            if not link.startswith("https://"):
                problems.append(f"{readme}: not an absolute HTTPS link: {link}")

    for path in sources:
        text = path.read_text()
        for link in destinations(text):
            target = posixpath.normpath(urlsplit(link).path)
            if "/docs/guide/src/" in f"/{target}/":
                problems.append(f"{path}: link to rendered pages, not guide source: {link}")
        for match in GUIDE_LINK.finditer(text):
            chapter, _, anchor = match.group().removeprefix(SITE).partition("#")
            page = BOOK / (chapter or "index.html")
            if not page.is_file() or (anchor and f'id="{anchor}"' not in page.read_text()):
                problems.append(f"{path}: missing page or anchor: {match.group()}")

    for problem in problems:
        print(problem)
    print(f"Guide entry points: {len(problems)} problems")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
