#!/usr/bin/env python3
import json,pathlib,sys
def send(value):
    raw=json.dumps(value).encode();sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode()+raw);sys.stdout.buffer.flush()
def reply(r,body=None):send(dict(type='response',request_seq=r['seq'],command=r['command'],success=True,body=body or {}))
launch=None;points=[];line=1
while header:=sys.stdin.buffer.readline():
    size=int(header.split(b':')[1]);assert sys.stdin.buffer.readline()==b'\r\n';r=json.loads(sys.stdin.buffer.read(size));cmd=r['command'];args=r.get('arguments',{})
    with pathlib.Path('workflow-dap.jsonl').open('a') as log:log.write(json.dumps(r)+'\n')
    if cmd=='initialize':reply(r,dict(supportsConfigurationDoneRequest=True,supportsRestartRequest=True,supportsConditionalBreakpoints=True))
    elif cmd in ('launch','attach'):
        if cmd=='attach':assert args['processId']>0
        launch=r;send(dict(type='event',event='initialized'))
    elif cmd=='configurationDone':
        reply(r);reply(launch);send(dict(type='event',event='stopped',body=dict(threadId=1)))
    elif cmd=='setBreakpoints':
        points=args['breakpoints'];reply(r,dict(breakpoints=[dict(id=i+1,verified=True,line=p['line']) for i,p in enumerate(points)]))
    elif cmd=='stackTrace':reply(r,dict(stackFrames=[dict(id=10,name='fixture',source=dict(path='00-main.rs'),line=line)]))
    elif cmd=='scopes':reply(r,dict(scopes=[]))
    elif cmd in ('continue','restart'):
        if cmd=='continue' and points:line=points[-1]['line']
        else:line=1
        reply(r);send(dict(type='event',event='continued',body=dict(threadId=1)));send(dict(type='event',event='stopped',body=dict(threadId=1)))
    elif cmd=='disconnect':reply(r);break
    else:reply(r)
