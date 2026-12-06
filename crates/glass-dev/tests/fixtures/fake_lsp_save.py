#!/usr/bin/env python3
"""Offline LSP: import cleanup, formatting, and a controllable formatter failure."""
import json,pathlib,sys
files={}
def read():
    length=0
    while True:
        line=sys.stdin.buffer.readline()
        if not line:return None
        if line==b'\r\n':break
        if line.lower().startswith(b'content-length:'):length=int(line.split(b':',1)[1])
    return json.loads(sys.stdin.buffer.read(length))
def send(value):
    raw=json.dumps(value).encode();sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode()+raw);sys.stdout.buffer.flush()
def edit(text,new):
    lines=text.split('\n');return dict(range=dict(start=dict(line=0,character=0),end=dict(line=len(lines)-1,character=len(lines[-1].encode('utf-16-le'))//2)),newText=new)
while (request:=read()) is not None:
    method=request['method'];p=request.get('params',{});d=p.get('textDocument',{});uri=d.get('uri')
    if method=='textDocument/didOpen':files[uri]=(d['version'],d['text']);continue
    if method=='textDocument/didChange':files[uri]=(d['version'],p['contentChanges'][-1]['text']);continue
    if 'id' not in request:continue
    text=files.get(uri,(0,''))[1]
    with pathlib.Path('save-lsp-requests.jsonl').open('a') as f:f.write(json.dumps(dict(method=method,text=text))+'\n')
    if method=='initialize':result=dict(capabilities=dict(documentFormattingProvider=True,codeActionProvider=dict(codeActionKinds=['source.organizeImports'])))
    elif method=='textDocument/codeAction':
        new=text.replace('use unused;\n','');result=[dict(title='Organize imports',kind='source.organizeImports',edit=dict(documentChanges=[dict(textDocument=dict(uri=uri,version=files[uri][0]),edits=[edit(text,new)])]))]
    elif method=='textDocument/formatting':
        if pathlib.Path('.fake-format-failure').exists():
            send(dict(jsonrpc='2.0',id=request['id'],error=dict(code=-32603,message='formatter fixture failed')));continue
        assert 'use unused;' not in text
        result=[edit(text,text.replace('fn   demo( ){ }','fn demo() {}'))]
    else:result=None
    send(dict(jsonrpc='2.0',id=request['id'],result=result))
