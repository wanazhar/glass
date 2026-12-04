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
    if 'id' not in request:continue
    method=request['method']
    if method=='initialize':result=dict(capabilities=dict(completionProvider={}))
    elif method=='textDocument/completion':result=[dict(label=language+'_only',insertText=language+'_only',kind=3)]
    else:result=None
    raw=json.dumps(dict(jsonrpc='2.0',id=request['id'],result=result)).encode()
    sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode()+raw);sys.stdout.buffer.flush()
