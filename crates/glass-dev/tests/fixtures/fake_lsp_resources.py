#!/usr/bin/env python3
"""Ordered rename/create/delete refactor, including edits after a rename."""
import json,sys
from pathlib import Path
from urllib.parse import unquote,urlparse
versions={}
while line:=sys.stdin.buffer.readline():
 size=int(line.split(b':')[1]);assert sys.stdin.buffer.readline()==b'\r\n';req=json.loads(sys.stdin.buffer.read(size));method=req.get('method');p=req.get('params',{})
 if method in ('textDocument/didOpen','textDocument/didChange'): versions[p['textDocument']['uri']]=p['textDocument']['version']
 if method=='textDocument/didClose': versions.pop(p['textDocument']['uri'],None)
 if 'id' not in req:continue
 if method=='initialize':
  assert p['capabilities']['workspace']['workspaceEdit']['resourceOperations']==['create','rename','delete']
  result={'capabilities':{'textDocumentSync':1,'codeActionProvider':True}}
 elif method=='textDocument/codeAction':
  uri=p['textDocument']['uri'];root=Path(unquote(urlparse(uri).path)).parent;renamed=(root/'renamed.rs').as_uri();created=(root/'new_helper.rs').as_uri()
  start={'start':{'line':0,'character':0},'end':{'line':0,'character':0}}
  result=[{'title':'Move source and update related files','kind':'refactor.rewrite','edit':{'documentChanges':[
   {'kind':'rename','oldUri':uri,'newUri':renamed},
   {'textDocument':{'uri':renamed,'version':versions[uri]},'edits':[{'range':start,'newText':'// moved\n'}]},
   {'kind':'create','uri':created},
   {'textDocument':{'uri':created,'version':None},'edits':[{'range':start,'newText':'pub fn helper() {}\n'}]},
   {'kind':'delete','uri':(root/'helper.rs').as_uri()}
  ]}}]
 else:result=None
 raw=json.dumps({'jsonrpc':'2.0','id':req['id'],'result':result}).encode();sys.stdout.buffer.write(f'Content-Length: {len(raw)}\r\n\r\n'.encode()+raw);sys.stdout.buffer.flush()
