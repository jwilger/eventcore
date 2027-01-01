#!/usr/bin/env python3
"""Check the guide's internal links, heading anchors and code includes.

mdBook renders a missing `{{#include}}` target or anchor as an error message
inside the page instead of failing the build, and it does not check links at
all. Run from the repository root: `python3 scripts/check-guide.py`.
"""

import glob
import os
import re
import sys

ROOT = "docs/guide/src"
INCLUDE = re.compile(r"\{\{#include\s+([^}\s:]+)(?::([\w-]+))?\s*\}\}")
LINK = re.compile(r"\]\(([^)\s]+)\)")
FENCE = re.compile(r"```.*?```", re.S)


def slug(heading):
    heading = heading.strip().lower().replace("`", "")
    heading = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", heading)
    heading = re.sub(r"[^\w\- ]", "", heading)
    return heading.replace(" ", "-")


def headings(path):
    found = set()
    in_fence = False
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            if line.startswith("```"):
                in_fence = not in_fence
            elif not in_fence and re.match(r"#+ ", line):
                found.add(slug(re.sub(r"^#+ ", "", line)))
    return found


def main():
    chapters = {
        os.path.normpath(path): headings(path)
        for path in glob.glob(f"{ROOT}/**/*.md", recursive=True)
    }
    with open(f"{ROOT}/SUMMARY.md", encoding="utf-8") as handle:
        summary = handle.read()
    problems = []

    for path in sorted(chapters):
        with open(path, encoding="utf-8") as handle:
            text = handle.read()
        here = os.path.dirname(path)

        relative = os.path.relpath(path, ROOT)
        if relative != "SUMMARY.md" and relative not in summary:
            problems.append(f"{path}: not listed in SUMMARY.md")

        for target, anchor in INCLUDE.findall(text):
            source = os.path.normpath(os.path.join(here, target))
            if not os.path.isfile(source):
                problems.append(f"{path}: include target missing: {target}")
                continue
            if anchor:
                with open(source, encoding="utf-8") as handle:
                    body = handle.read()
                for marker in (f"ANCHOR: {anchor}", f"ANCHOR_END: {anchor}"):
                    if not re.search(rf"{re.escape(marker)}\s*$", body, re.M):
                        problems.append(
                            f"{path}: {target} has no `{marker}`"
                        )

        for target in LINK.findall(FENCE.sub("", text)):
            if re.match(r"(https?:|mailto:)", target):
                continue
            file_part, _, anchor = target.partition("#")
            linked = (
                os.path.normpath(os.path.join(here, file_part))
                if file_part
                else path
            )
            if not os.path.exists(linked):
                problems.append(f"{path}: broken link: {target}")
            elif anchor and linked.endswith(".md"):
                if anchor not in chapters.get(linked, ()):
                    problems.append(f"{path}: no such heading: {target}")

    for problem in problems:
        print(problem)
    print(f"{len(chapters)} chapters checked, {len(problems)} problems")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())
