#!/usr/bin/env python3
"""Move changelog.d/*.md fragments (W13) into the unreleased section of the CHANGELOG.md beside them.

    ./scripts/changelog-collect.py                     # every changelog.d/ below the current folder
    ./scripts/changelog-collect.py path/to/CHANGELOG.md
    ./scripts/changelog-collect.py --check             # exit 1 if any fragment is waiting

Run it in the PR that prepares a release, before `## Unreleased` becomes `## <version>`.
The unreleased section is the first `##` heading with "unreleased" in it, in any form.
A bullet under a `###` heading in the fragment goes under the same heading in the changelog.
A heading the section does not have yet is added, in Keep a Changelog order where it knows
the name. Bullets before any heading go before the section's first `###`. The fragments are
deleted. Stock python3. A copy of tools/changelog_collect.py in jitter-ai-agent.
"""

import argparse
import os
import re
import sys
from pathlib import Path

ORDER = ["added", "changed", "deprecated", "removed", "fixed", "security"]
UNRELEASED = re.compile(r"^## .*unreleased", re.IGNORECASE)
SKIP_DIRS = {".git", "target", "node_modules", ".venv"}


def fragments(changelog):
    folder = changelog.parent / "changelog.d"
    if not folder.is_dir():
        return []
    return sorted(p for p in folder.glob("*.md")
                  if p.is_file() and not p.name.startswith(".") and p.name.lower() != "readme.md")


def parse(text):
    """Split a fragment into (heading or None, lines) blocks, in order."""
    blocks = [(None, [])]
    for line in text.splitlines():
        if line.startswith("### "):
            blocks.append((line[4:].strip(), []))
        else:
            blocks[-1][1].append(line)
    return [(h, trim(lines)) for h, lines in blocks if trim(lines)]


def trim(lines):
    start = 0
    while start < len(lines) and not lines[start].strip():
        start += 1
    end = len(lines)
    while end > start and not lines[end - 1].strip():
        end -= 1
    return lines[start:end]


def rank(heading):
    name = heading.lower()
    return ORDER.index(name) if name in ORDER else len(ORDER)


def section_bounds(lines):
    """(start, end) of the unreleased section's body. Adds `## Unreleased` if it is missing."""
    for i, line in enumerate(lines):
        if UNRELEASED.match(line):
            start = i + 1
            break
    else:
        first = next((i for i, l in enumerate(lines) if l.startswith("## ")), len(lines))
        lines[first:first] = ["## Unreleased", ""]
        start = first + 1
    end = next((i for i in range(start, len(lines)) if lines[i].startswith("## ")), len(lines))
    return start, end


def end_of_content(lines, start, end):
    """Index just after the last non-blank line in lines[start:end], or start."""
    while end > start and not lines[end - 1].strip():
        end -= 1
    return end


def merge(lines, heading, body):
    start, end = section_bounds(lines)
    subs = [(i, lines[i][4:].strip()) for i in range(start, end) if lines[i].startswith("### ")]

    if heading is None:
        at = end_of_content(lines, start, subs[0][0] if subs else end)
        lines[at:at] = ([""] if at == start else []) + body + [""]
        return

    for n, (i, name) in enumerate(subs):
        if name.lower() == heading.lower():
            at = end_of_content(lines, i + 1, subs[n + 1][0] if n + 1 < len(subs) else end)
            lines[at:at] = ([""] if at == i + 1 else []) + body + [""]
            return

    later = next((i for i, name in subs if rank(name) > rank(heading)), None)
    at = later if later is not None else end_of_content(lines, start, end)
    lines[at:at] = ["", "### " + heading, ""] + body + [""]


def tidy(lines):
    """One blank line between blocks of the unreleased section, and one before the next `##`."""
    start, end = section_bounds(lines)
    body = []
    for line in lines[start:end]:
        if not line.strip() and (not body or not body[-1].strip()):
            continue
        if line.startswith("### ") and body and body[-1].strip():
            body.append("")
        body.append(line)
    while body and not body[-1].strip():
        body.pop()
    lines[start:end] = [""] + body + ([""] if end < len(lines) else [])


def collect(changelog, found):
    lines = changelog.read_text(encoding="utf-8").splitlines()
    for frag in found:
        for heading, body in parse(frag.read_text(encoding="utf-8")):
            merge(lines, heading, body)
    tidy(lines)
    changelog.write_text("\n".join(lines) + "\n", encoding="utf-8")
    for frag in found:
        frag.unlink()
        print("{} -> {}".format(frag, changelog))


def find_changelogs(root):
    for folder, dirs, _files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS)
        if Path(folder).name == "changelog.d":
            yield Path(folder).parent / "CHANGELOG.md"


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("changelogs", nargs="*", type=Path, help="CHANGELOG.md files, default: search")
    parser.add_argument("--check", action="store_true", help="only report waiting fragments, exit 1 if any")
    args = parser.parse_args()

    changelogs = args.changelogs or list(find_changelogs(Path.cwd()))
    waiting = 0
    for changelog in changelogs:
        found = fragments(changelog)
        if not found:
            continue
        if not changelog.is_file():
            print("{}: changelog.d/ has fragments but no CHANGELOG.md beside it".format(changelog.parent))
            return 1
        waiting += len(found)
        if args.check:
            for frag in found:
                print("{} waits to go into {}".format(frag, changelog))
        else:
            collect(changelog, found)
    if args.check and waiting:
        print("run scripts/changelog-collect.py to move them into CHANGELOG.md")
    return 1 if args.check and waiting else 0


if __name__ == "__main__":
    sys.exit(main())
