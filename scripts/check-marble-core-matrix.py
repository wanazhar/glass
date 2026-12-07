#!/usr/bin/env python3
"""Check that the Glass Core capability matrix in docs/marble.md lists exactly
the Core methods the Marble host calls.

The code side is every Core method literal in crates/glass-marble/src plus the
method behind each glass-runtime-client function Marble calls on a client. The
doc side is the backticked methods in the matrix's "Core methods Marble calls"
column. Any difference fails, so the matrix cannot drift from the code.
"""
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
METHOD = r"(?:initialize|(?:durable|session|turn|tool|models|auth|commands|runtime|human)/[A-Za-z/]+)"
HEADING = "## Glass Core capability matrix"
COLUMN = "Core methods Marble calls"


def client_methods():
    source = (ROOT / "crates/glass-runtime-client/src/lib.rs").read_text()
    methods = {}
    for block in re.split(r"\n\s*pub fn ", source)[1:]:
        name = re.match(r"(\w+)", block).group(1)
        found = re.search(r'"(%s)"' % METHOD, block)
        if found:
            methods[name] = found.group(1)
    return methods


def code_methods():
    client = client_methods()
    called = set()
    for path in sorted((ROOT / "crates/glass-marble/src").rglob("*.rs")):
        text = path.read_text()
        text = text.split("#[cfg(test)]\nmod tests")[0]
        called.update(re.findall(r'"(%s)"' % METHOD, text))
        for name in re.findall(r"client\s*\.\s*(\w+)\s*\(", text):
            if name in client:
                called.add(client[name])
    called.discard("runtime/event")
    return called


def doc_methods():
    text = (ROOT / "docs/marble.md").read_text()
    if HEADING not in text:
        sys.exit(f"docs/marble.md has no '{HEADING}' section")
    section = text.split(HEADING, 1)[1].split("\n## ", 1)[0]
    rows = [line for line in section.splitlines() if line.startswith("|")]
    header = [cell.strip() for cell in rows[0].strip("|").split("|")]
    if COLUMN not in header:
        sys.exit(f"the matrix has no '{COLUMN}' column")
    index = header.index(COLUMN)
    listed = set()
    for row in rows[2:]:
        cells = [cell.strip() for cell in row.strip("|").split("|")]
        listed.update(re.findall(r"`(%s)`" % METHOD, cells[index]))
    return listed


def main():
    code, doc = code_methods(), doc_methods()
    missing, stale = sorted(code - doc), sorted(doc - code)
    for method in missing:
        print(f"docs/marble.md: Marble calls `{method}` but the matrix does not list it")
    for method in stale:
        print(f"docs/marble.md: the matrix lists `{method}` but Marble never calls it")
    if missing or stale:
        return 1
    print(f"Marble/Core matrix matches the code: {len(code)} methods")
    return 0


if __name__ == "__main__":
    sys.exit(main())
