#!/usr/bin/env python3
"""Small stdio LSP fixture that returns a two-file rename WorkspaceEdit."""

import json
import sys
import time
from pathlib import Path
from urllib.parse import quote, unquote, urlparse


def read_message():
    content_length = None
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line in (b"\r\n", b"\n"):
            break
        name, _, value = line.decode("ascii").partition(":")
        if name.lower() == "content-length":
            content_length = int(value.strip())
    if content_length is None:
        raise RuntimeError("LSP request omitted Content-Length")
    return json.loads(sys.stdin.buffer.read(content_length))


def write_message(message):
    payload = json.dumps(message, separators=(",", ":")).encode("utf-8")
    sys.stdout.buffer.write(f"Content-Length: {len(payload)}\r\n\r\n".encode("ascii"))
    sys.stdout.buffer.write(payload)
    sys.stdout.buffer.flush()


documents = {}
versions = {}
rename_attempts = 0
slow_references = False
modified_references = False
references_attempts = 0
workspace_quick_fix = '--workspace-quick-fix' in sys.argv
quick_fix = '--quick-fix' in sys.argv or workspace_quick_fix

while True:
    request = read_message()
    if request is None:
        break
    method = request.get("method")
    request_id = request.get("id")
    if request_id is None:
        params = request.get("params", {})
        if method == "textDocument/didOpen":
            document = params.get("textDocument", {})
            documents[document.get("uri")] = document.get("text", "")
            versions[document.get("uri")] = document["version"]
            if quick_fix and document["uri"].endswith("main.rs"):
                assert "let wrong" in document["text"]
                write_message({
                    "jsonrpc": "2.0",
                    "method": "textDocument/publishDiagnostics",
                    "params": {"uri": document["uri"], "version": document["version"], "diagnostics": [{
                        "range": {"start": {"line": 0, "character": 16}, "end": {"line": 0, "character": 21}},
                        "severity": 2, "code": 123, "source": "fixture", "message": "rename wrong binding",
                        "data": {"token": "fixture-token"}
                    }]}
                })
        elif method == "textDocument/didChange":
            document = params.get("textDocument", {})
            changes = params.get("contentChanges", [])
            if changes:
                documents[document.get("uri")] = changes[0].get("text", "")
                versions[document.get("uri")] = document["version"]
        continue
    if method == "initialize":
        if quick_fix:
            kinds = request["params"]["capabilities"]["textDocument"]["codeAction"]["codeActionLiteralSupport"]
            assert "quickfix" in kinds["codeActionKind"]["valueSet"]
        result = {"capabilities": {"renameProvider": True, "textDocumentSync": 1}}
    elif method == "textDocument/codeAction" and quick_fix:
        params = request["params"]
        diag = params["context"]["diagnostics"][0]
        assert params["context"]["only"] == ["quickfix"]
        assert diag["data"] == {"token": "fixture-token"} and diag["code"] == 123
        assert params["range"] == diag["range"]
        uri = params["textDocument"]["uri"]
        result = [
            {"title": "Unsupported command", "command": "fixture.command"},
            {"title": "Rename binding to right", "kind": "quickfix",
             "edit": {"changes": {uri: [{"range": diag["range"], "newText": "right"}]}}},
        ]
        if workspace_quick_fix:
            helper = Path(unquote(urlparse(uri).path)).with_name("helper.rs").as_uri()
            assert versions[uri] == 1 and versions[helper] == 2
            assert documents[helper].startswith("// unsaved helper\n")
            helper_line = {"start": {"line": 1, "character": 10}, "end": {"line": 1, "character": 15}}
            result = [
                {"title": "Unsupported command", "command": "fixture.command"},
                {"title": "Rename related bindings", "kind": "quickfix", "edit": {"documentChanges": [
                    {"textDocument": {"uri": uri, "version": versions[uri]}, "edits": [{"range": diag["range"], "newText": "right"}]},
                    {"textDocument": {"uri": helper, "version": versions[helper]}, "edits": [{"range": helper_line, "newText": "right"}]}
                ]}},
                {"title": "Stale document edit", "kind": "quickfix", "edit": {"documentChanges": [
                    {"textDocument": {"uri": uri, "version": versions[uri]}, "edits": [{"range": diag["range"], "newText": "right"}]},
                    {"textDocument": {"uri": helper, "version": versions[helper] - 1}, "edits": [{"range": helper_line, "newText": "right"}]}
                ]}},
            ]
    elif method == "textDocument/references":
        references_attempts += 1
        if modified_references and references_attempts == 1:
            write_message({"jsonrpc": "2.0", "id": request_id,
                           "error": {"code": -32801, "message": "content modified"}})
            continue
        if slow_references:
            time.sleep(0.4)
        source_uri = request["params"]["textDocument"]["uri"]
        result = [{"uri": source_uri, "range": {"start": {"line": 1, "character": 3}, "end": {"line": 1, "character": 11}}}]
    elif method == "textDocument/rename":
        rename_attempts += 1
        if request["params"].get("newName") == "retry_once" and rename_attempts == 1:
            write_message({
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32801, "message": "content modified"},
            })
            continue
        if request["params"].get("newName") == "retry_empty_once" and rename_attempts == 1:
            write_message({"jsonrpc": "2.0", "id": request_id, "result": {"documentChanges": []}})
            continue
        if request["params"].get("newName") == "retry_slow_references" and rename_attempts <= 2:
            slow_references = True
            write_message({"jsonrpc": "2.0", "id": request_id, "result": {"documentChanges": []}})
            continue
        if request["params"].get("newName") == "retry_modified_references":
            modified_references = True
            if rename_attempts <= 2:
                write_message({"jsonrpc": "2.0", "id": request_id, "result": None})
                continue
            assert references_attempts >= 2, "retry the invalidated references probe before renaming"
        source_uri = request["params"]["textDocument"]["uri"]
        source_path = Path(unquote(urlparse(source_uri).path))
        call_path = source_path.with_name("second.rs")
        source_uri = "file://" + quote(str(source_path))
        call_uri = "file://" + quote(str(call_path))
        if "// unsaved first\n" not in documents.get(source_uri, ""):
            write_message({
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32602, "message": "rename did not receive the unsaved source buffer"},
            })
            continue
        if "// unsaved second\n" not in documents.get(call_uri, ""):
            write_message({
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32602, "message": "rename did not receive the unsaved call-site buffer"},
            })
            continue
        result = {
            "documentChanges": [
                {
                    "textDocument": {"uri": source_uri, "version": 1},
                    "edits": [
                        {
                            "range": {
                                "start": {"line": 1, "character": 3},
                                "end": {"line": 1, "character": 11},
                            },
                            "newText": "new_name",
                        }
                    ],
                },
                {
                    "textDocument": {"uri": call_uri, "version": 1},
                    "edits": [
                        {
                            "range": {
                                "start": {"line": 1, "character": 0},
                                "end": {"line": 1, "character": 8},
                            },
                            "newText": "new_name",
                        }
                    ],
                },
            ]
        }
    elif method == "textDocument/rangeFormatting":
        source_uri = request["params"]["textDocument"]["uri"]
        selection = request["params"]["range"]
        if "// unsaved first\n" not in documents.get(source_uri, ""):
            write_message({
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32602, "message": "range format did not receive the unsaved source buffer"},
            })
            continue
        if selection != {
            "start": {"line": 1, "character": 3},
            "end": {"line": 1, "character": 11},
        }:
            write_message({
                "jsonrpc": "2.0",
                "id": request_id,
                "error": {"code": -32602, "message": "range format received the wrong selected range"},
            })
            continue
        result = [{"range": selection, "newText": "formatted"}]
    elif method == "shutdown":
        result = None
    else:
        result = None
    write_message({"jsonrpc": "2.0", "id": request_id, "result": result})
