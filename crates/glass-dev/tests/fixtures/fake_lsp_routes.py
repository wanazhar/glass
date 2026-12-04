#!/usr/bin/env python3
import json,pathlib,sys
language=sys.argv[1]
def read():
    length=0
    while True:
        line=sys.stdin.buffer.readline()
        if not line:return None
        if line==b'\r\n':break
        if line.lower().startswith(b'content-length:'):length=int(line.split(b':',1)[1])
    return json.loads(sys.stdin.buffer.read(length))
while (request:=read()) is not None:
    with pathlib.Path('route-'+language+'.jsonl').open('a') as log:log.write(json.dumps(request)+'\n')
    if request.get('method') in ('textDocument/didOpen','textDocument/didChange'):
        document=request['params']['textDocument']
        notification=dict(jsonrpc='2.0',method='textDocument/publishDiagnostics',params=dict(
            uri=document['uri'],version=document['version'],diagnostics=[dict(
                range=dict(start=dict(line=0,character=0),end=dict(line=0,character=1)),
                severity=2,message=language+'_diagnostic')]))
        raw=json.dumps(notification).encode()
        sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode()+raw);sys.stdout.buffer.flush()
    if 'id' not in request:continue
    method=request['method']
    if method=='initialize':result=dict(capabilities=dict(completionProvider={}))
    elif method=='textDocument/completion':result=[dict(label=language+'_only',insertText=language+'_only',kind=3)]
    else:result=None
    raw=json.dumps(dict(jsonrpc='2.0',id=request['id'],result=result)).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode()+raw);sys.stdout.buffer.flush()
