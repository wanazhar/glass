#!/usr/bin/env python3
"""Offline selection and version-aware refactor server."""
import json
import sys
from pathlib import Path
from urllib.parse import unquote, urlparse

documents = {}
versions = {}

def read():
    header = sys.stdin.buffer.readline()
    if not header:
        return None
    size = int(header.split(b":")[1])
    assert sys.stdin.buffer.readline() == b"\r\n"
    return json.loads(sys.stdin.buffer.read(size))

def reply(request, result):
    raw = json.dumps({"jsonrpc": "2.0", "id": request["id"], "result": result}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(raw)}\r\n\r\n".encode() + raw)
    sys.stdout.buffer.flush()

while request := read():
    method = request.get("method")
    params = request.get("params", {})
    if method in ("textDocument/didOpen", "textDocument/didChange"):
        doc = params["textDocument"]
        uri = doc["uri"]
        documents[uri] = doc["text"] if method.endswith("didOpen") else params["contentChanges"][0]["text"]
        versions[uri] = doc["version"]
    if "id" not in request:
        continue
    if method == "initialize":
        result = {"capabilities": {"textDocumentSync": 1, "codeActionProvider": {"resolveProvider": True}}}
    elif method == "textDocument/codeAction":
        uri = params["textDocument"]["uri"]
        assert "refactor" in params["context"]["only"]
        helper = Path(unquote(urlparse(uri).path)).with_name("helper.rs").as_uri()
        assert documents[uri].startswith("// unsaved") and documents[helper].startswith("// unsaved")
        if "--cursor" not in sys.argv:
            assert params["range"] == {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 6}}
        changes = []
        for target in (uri, helper):
            changes.append({"textDocument": {"uri": target, "version": versions[target]}, "edits": [{"range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 6}}, "newText": "extracted"}]})
        edit = {"documentChanges": changes}
        result = [
            {"title": "Extract shared helper", "kind": "refactor.extract", "edit": edit},
            {"title": "Organize imports", "kind": "source.organizeImports", "data": {"edit": edit}},
            {"title": "Command action", "kind": "refactor.inline", "command": {"command": "arbitrary.command"}},
            {"title": "Disabled action", "kind": "refactor.extract", "disabled": {"reason": "unavailable"}, "edit": edit},
            {"title": "Stale action", "kind": "refactor.extract", "edit": {"documentChanges": [{"textDocument": {"uri": helper, "version": versions[helper] - 1}, "edits": changes[0]["edits"]}]}},
        ]
    elif method == "codeAction/resolve":
        result = dict(params, edit=params["data"]["edit"])
    elif method == "shutdown":
        result = None
    else:
        result = None
    reply(request, result)
