#!/usr/bin/env python3
"""Publish diagnostics ahead of an unrelated request's response."""
import json
import sys


def send(value):
    body = json.dumps({"jsonrpc": "2.0", **value}).encode()
    sys.stdout.buffer.write(f"Content-Length: {len(body)}\r\n\r\n".encode() + body)
    sys.stdout.buffer.flush()


def diagnostic(uri, version):
    send({"method": "textDocument/publishDiagnostics", "params": {
        "uri": uri, "version": version,
        "diagnostics": [{"range": {"start": {"line": 0, "character": 0},
                                   "end": {"line": 0, "character": 1}},
                         "message": f"version {version}", "severity": 1}],
    }})


while True:
    length = None
    while True:
        header = sys.stdin.buffer.readline()
        if not header:
            sys.exit(0)
        if header in (b"\r\n", b"\n"):
            break
        if header.lower().startswith(b"content-length:"):
            length = int(header.split(b":", 1)[1])
    message = json.loads(sys.stdin.buffer.read(length))
    method = message.get("method")
    if method == "initialize":
        send({"id": message["id"], "result": {"capabilities": {"hoverProvider": True}}})
    elif method in ("textDocument/didOpen", "textDocument/didChange"):
        document = message["params"]["textDocument"]
        diagnostic(document["uri"], document["version"])
        if document["version"] > 1:
            diagnostic(document["uri"], document["version"] - 1)
    elif method == "exit":
        break
    elif "id" in message:
        send({"id": message["id"], "result": None})
