#!/usr/bin/env python3
"""Offline DAP with advanced breakpoint capabilities and request receipts."""
import json
import pathlib
import sys

def send(message):
    raw = json.dumps(message).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode() + raw)
    sys.stdout.buffer.flush()
def reply(request, body=None):
    send(dict(type='response', request_seq=request['seq'], command=request['command'], success=True, body=body or {}))
launch = None
while header := sys.stdin.buffer.readline():
    size = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(size))
    with pathlib.Path('advanced-dap.jsonl').open('a') as log:
        log.write(json.dumps(request) + '\n')
    method = request['command']
    args = request.get('arguments', {})
    if method == 'initialize':
        reply(request, dict(supportsConfigurationDoneRequest=True, supportsLogPoints=True,
                            supportsFunctionBreakpoints=True, supportsDataBreakpoints=True,
                            exceptionBreakpointFilters=[dict(filter='raised', label='Raised exceptions')]))
    elif method == 'launch':
        launch = request
        send(dict(type='event', event='initialized'))
    elif method in ('setBreakpoints', 'setFunctionBreakpoints', 'setDataBreakpoints'):
        reply(request, dict(breakpoints=[dict(id=i+1, verified=True) for i, _ in enumerate(args['breakpoints'])]))
    elif method == 'dataBreakpointInfo':
        reply(request, dict(dataId='data:' + args['name'], description='fixture value storage', accessTypes=['read', 'write', 'readWrite'], canPersist=False))
    elif method == 'configurationDone':
        reply(request)
        reply(launch)
        send(dict(type='event', event='stopped', body=dict(threadId=1)))
    elif method == 'stackTrace':
        reply(request, dict(stackFrames=[dict(id=10, name='fixture', source=dict(path='00-main.rs'), line=1)]))
    elif method == 'scopes':
        reply(request, dict(scopes=[]))
    elif method == 'continue':
        reply(request)
        send(dict(type='event', event='continued', body=dict(threadId=1)))
    elif method == 'disconnect':
        reply(request)
        break
    else:
        reply(request)
