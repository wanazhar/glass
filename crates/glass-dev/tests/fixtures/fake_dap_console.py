#!/usr/bin/env python3
"""Offline DAP REPL/locals adapter with frame identity and stale-stop receipts."""
import json
import pathlib
import sys
import threading
import time

output_lock = threading.Lock()
def send(message):
    raw = json.dumps(message).encode()
    with output_lock:
        sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode() + raw)
        sys.stdout.buffer.flush()
def reply(request, body=None):
    send(dict(type='response', request_seq=request['seq'], command=request['command'], success=True, body=body or {}))
def changes():
    marker = pathlib.Path('.fake-change-stop')
    while True:
        if marker.exists():
            marker.unlink()
            send(dict(type='event', event='continued', body=dict(threadId=1)))
            send(dict(type='event', event='stopped', body=dict(threadId=1, reason='step')))
        time.sleep(.05)
threading.Thread(target=changes, daemon=True).start()
count = '41'
launch = None
while header := sys.stdin.buffer.readline():
    size = int(header.split(b':')[1])
    assert sys.stdin.buffer.readline() == b'\r\n'
    request = json.loads(sys.stdin.buffer.read(size))
    with pathlib.Path('console-dap.jsonl').open('a') as log:
        log.write(json.dumps(request) + '\n')
    method = request['command']
    args = request.get('arguments', {})
    if method == 'initialize':
        expression_only = pathlib.Path('.fake-expression-only').exists()
        reply(request, dict(supportsConfigurationDoneRequest=True, supportsSetVariable=not expression_only, supportsSetExpression=True))
    elif method == 'launch':
        launch = request
        send(dict(type='event', event='initialized'))
    elif method == 'configurationDone':
        reply(request)
        reply(launch)
        send(dict(type='event', event='stopped', body=dict(threadId=1)))
    elif method == 'stackTrace':
        reply(request, dict(stackFrames=[dict(id=10, name='top', source=dict(path='00-main.rs'), line=1),
                                         dict(id=20, name='caller', source=dict(path='00-main.rs'), line=1)]))
    elif method == 'scopes':
        reply(request, dict(scopes=[dict(name='Locals', presentationHint='locals', variablesReference=7 if args['frameId']==10 else 9)]))
    elif method == 'variables':
        if args['variablesReference'] == 8:
            values = [dict(name='field', value='99', type='int', variablesReference=0, evaluateName='obj.field')]
        else:
            values = [dict(name='count', value=count if args['variablesReference']==7 else '100', type='int', variablesReference=0, evaluateName='count'),
                      dict(name='obj', value='{field:99}', type='object', variablesReference=8, evaluateName='obj')]
        reply(request, dict(variables=values))
    elif method == 'evaluate':
        assert args['context'] == 'repl'
        if args['expression'] == 'obj':
            reply(request, dict(result='{field:99}', variablesReference=8))
        else:
            reply(request, dict(result=str(int(count)+1), variablesReference=0))
    elif method in ('setVariable', 'setExpression'):
        assert args['value'] == '55'
        if method == 'setVariable':
            assert args['name'] == 'count' and args['variablesReference'] == 7
        else:
            assert args['expression'] == 'count' and args['frameId'] == 10
        count = args['value']
        reply(request, dict(value=count, variablesReference=0))
    elif method == 'continue':
        reply(request)
        send(dict(type='event', event='continued', body=dict(threadId=1)))
    elif method == 'disconnect':
        reply(request)
        break
    else:
        reply(request)
