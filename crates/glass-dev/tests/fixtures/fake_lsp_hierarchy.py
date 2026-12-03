#!/usr/bin/env python3
"""Offline LSP hierarchy fixture, including cycles and Unicode positions."""
import json
import sys
import pathlib
from urllib.parse import urlparse, unquote

def read():
    length = 0
    while True:
        line = sys.stdin.buffer.readline()
        if not line:
            return None
        if line == b'\r\n':
            break
        if line.lower().startswith(b'content-length:'):
            length = int(line.split(b':', 1)[1])
    return json.loads(sys.stdin.buffer.read(length))
def write(message):
    data = json.dumps(message).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(data)}\r\n\r\n'.encode() + data)
    sys.stdout.buffer.flush()
def item(uri, name):
    return dict(name=name, kind=12, uri=uri, detail='fixture symbol',
                range=dict(start=dict(line=0, character=0), end=dict(line=0, character=12)),
                selectionRange=dict(start=dict(line=0, character=3), end=dict(line=0, character=6)),
                data=dict(uri=uri, name=name))
while (request := read()) is not None:
    method = request['method']
    params = request.get('params', {})
    if 'id' not in request:
        continue
    if method == 'initialize':
        result = dict(capabilities=dict(callHierarchyProvider=True, typeHierarchyProvider=True))
    elif method in ('textDocument/prepareCallHierarchy', 'textDocument/prepareTypeHierarchy'):
        uri = params['textDocument']['uri']
        result = [item(uri, 'helper_symbol' if uri.endswith('/helper.rs') else 'root_symbol')]
    elif method in ('callHierarchy/incomingCalls', 'callHierarchy/outgoingCalls', 'typeHierarchy/supertypes', 'typeHierarchy/subtypes'):
        source = params['item']
        path = pathlib.Path(unquote(urlparse(source['uri']).path))
        child = item(path.with_name('helper.rs').as_uri(), 'helper_symbol')
        if source['name'] == 'helper_symbol':
            child = item(path.with_name('00-main.rs').as_uri(), 'root_symbol')
        if method.startswith('callHierarchy/'):
            key = 'from' if method.endswith('incomingCalls') else 'to'
            result = [{key: child, 'fromRanges': [child['selectionRange']]}]
        else:
            result = [child]
    elif method == 'shutdown':
        result = None
    else:
        result = None
    write(dict(jsonrpc='2.0', id=request['id'], result=result))
