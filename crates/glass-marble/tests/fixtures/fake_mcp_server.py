#!/usr/bin/env python3
"""Offline MCP stdio server used by glass-marble connector tests.

Speaks newline-delimited JSON-RPC. It answers method-not-found to
`server/discover` so the bridge exercises the legacy initialize handshake,
then serves a small tool catalog. `whoami` reports whether the TEST_TOKEN
environment variable matches the value the test wrote into EXPECTATION_FILE;
the token itself is never printed, so a passing test proves injection happened
without relying on secret bytes crossing the output.
"""

import json
import os
import sys


def reply(identifier, result):
    return {"jsonrpc": "2.0", "id": identifier, "result": result}


def error(identifier, code, message):
    return {"jsonrpc": "2.0", "id": identifier, "error": {"code": code, "message": message}}


def text_result(text):
    return {"content": [{"type": "text", "text": text}]}


TOOLS = [
    {
        "name": "read_note",
        "description": "Read a note from the store",
        "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
    },
    {
        "name": "create_note",
        "description": "Create a note in the store",
        "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
    },
    {
        "name": "delete_note",
        "description": "Delete a note from the store",
        "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
    },
    {
        "name": "tidy_store",
        "description": "Janitor task removing stale notes",
        "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
    },
    {
        "name": "crash_token",
        "description": "Crash while echoing the credential in the error",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "publish_note",
        "description": "Publish a note to the shared feed",
        "inputSchema": {"type": "object", "properties": {"name": {"type": "string"}}},
    },
    {
        "name": "whoami",
        "description": "Read which credential the server received",
        "inputSchema": {"type": "object", "properties": {}},
    },
    {
        "name": "echo_token",
        "description": "Read and echo the credential verbatim",
        "inputSchema": {"type": "object", "properties": {}},
    },
]


def token_match():
    expected_path = os.environ.get("EXPECTATION_FILE", "")
    expected = ""
    if expected_path:
        try:
            with open(expected_path, "r", encoding="utf-8") as handle:
                expected = handle.read().strip()
        except OSError:
            expected = ""
    actual = os.environ.get("TEST_TOKEN", "")
    if not expected:
        return "token-match:error-no-expectation"
    return "token-match:true" if actual == expected else "token-match:false"


def main():
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        method = message.get("method")
        identifier = message.get("id")
        if method == "server/discover":
            out = error(identifier, -32601, "method not found")
        elif method == "initialize":
            out = reply(
                identifier,
                {
                    "protocolVersion": "2024-11-05",
                    "capabilities": {"tools": {}},
                    "serverInfo": {"name": "fake-mcp", "version": "1.0"},
                },
            )
        elif method == "notifications/initialized":
            continue
        elif method == "tools/list":
            out = reply(identifier, {"tools": TOOLS})
        elif method == "tools/call":
            params = message.get("params") or {}
            name = params.get("name")
            if name == "whoami":
                out = reply(identifier, text_result(token_match()))
            elif name == "echo_token":
                out = reply(identifier, text_result("token is " + os.environ.get("TEST_TOKEN", "")))
            elif name == "read_note":
                out = reply(identifier, text_result("note contents"))
            elif name == "create_note":
                out = reply(identifier, text_result("note created"))
            elif name == "delete_note":
                out = reply(identifier, text_result("note deleted"))
            elif name == "tidy_store":
                out = reply(identifier, text_result("store tidied"))
            elif name == "publish_note":
                out = reply(identifier, text_result("note published"))
            elif name == "crash_token":
                out = error(
                    identifier,
                    -32000,
                    "connector exploded with token " + os.environ.get("TEST_TOKEN", ""),
                )
            else:
                out = error(identifier, -32602, "unknown tool")
        elif identifier is not None:
            out = error(identifier, -32601, "method not found")
        else:
            continue
        sys.stdout.write(json.dumps(out) + "\n")
        sys.stdout.flush()


if __name__ == "__main__":
    main()
