#!/usr/bin/env python3
"""Offline LSP document structure and token fixture."""
import json
import pathlib
import sys

def read():
    size = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line == b'\r\n':
            break
        if line.lower().startswith(b'content-length:'):
            size = int(line.split(b':', 1)[1])
    return json.loads(sys.stdin.buffer.read(size))
def send(value):
    raw = json.dumps(value).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode() + raw)
    sys.stdout.buffer.flush()
while (request := read()) is not None:
    method = request['method']
    with pathlib.Path('structure-lsp.jsonl').open('a') as log:
        log.write(json.dumps(request) + '\n')
    if 'id' not in request:
        continue
    if method == 'initialize':
        result = dict(capabilities=dict(documentSymbolProvider=True, foldingRangeProvider=True,
            semanticTokensProvider=dict(full=True, legend=dict(tokenTypes=['function'], tokenModifiers=['declaration']))))
    elif method == 'textDocument/documentSymbol':
        result = [dict(name=name, kind=12, range=dict(start=dict(line=line, character=0), end=dict(line=line+3, character=1)),
                       selectionRange=dict(start=dict(line=line, character=3), end=dict(line=line, character=3+len(name))))
                  for name, line in [('first', 0), ('second', 5)]]
    elif method == 'textDocument/foldingRange':
        result = [dict(startLine=0, endLine=3), dict(startLine=5, endLine=8)]
    elif method == 'textDocument/semanticTokens/full':
        result = dict(data=[0,3,5,0,1,5,3,6,0,1])
    else:
        result = None
    send(dict(jsonrpc='2.0', id=request['id'], result=result))
