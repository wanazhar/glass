#!/usr/bin/env python3
"""Deterministic completion, navigation and signature fixtures."""
import json, sys
from pathlib import Path
from urllib.parse import unquote,urlparse
texts={}
while True:
    line=sys.stdin.buffer.readline()
    if not line: break
    size=int(line.split(b':')[1]);assert sys.stdin.buffer.readline()==b'\r\n'
    request=json.loads(sys.stdin.buffer.read(size));method=request.get('method');params=request.get('params',{})
    if method=='textDocument/didOpen': texts[params['textDocument']['uri']]=params['textDocument']['text']
    if method=='textDocument/didChange': texts[params['textDocument']['uri']]=params['contentChanges'][0]['text']
    if 'id' not in request: continue
    if method=='initialize': result={'capabilities':{'textDocumentSync':1,'completionProvider':{},'signatureHelpProvider':{'triggerCharacters':['(']}}}
    elif method=='textDocument/completion':
        uri=params['textDocument']['uri'];assert uri in texts
        result={'items':[{'label':'format','sortText':'1','insertText':'format'}, {'label':'foo(value)','sortText':'2','insertTextFormat':2,'textEdit':{'range':{'start':{'line':0,'character':0},'end':{'line':0,'character':2}},'newText':'foo(${1:value})$0'},'documentation':{'kind':'markdown','value':'# Foo\nCall foo with a value.'}}]}
    elif method=='textDocument/signatureHelp': result={'activeSignature':0,'signatures':[{'label':'foo(value: int) -> int','documentation':{'kind':'markdown','value':'Returns the supplied value.'}}]}
    elif method in ('textDocument/references','textDocument/implementation','textDocument/definition'):
        root=Path(unquote(urlparse(params['textDocument']['uri']).path)).parent
        result=[{'uri':(root/'helper.rs').as_uri(),'range':{'start':{'line':1,'character':3},'end':{'line':1,'character':6}}}]
    elif method=='textDocument/hover': result={'contents':{'kind':'markdown','value':'# foo\n```rust\nfn foo(value: i32)\n```\nReturns a value.'}}
    else: result=None
    data=json.dumps({'jsonrpc':'2.0','id':request['id'],'result':result}).encode();sys.stdout.buffer.write(f'Content-Length: {len(data)}\r\n\r\n'.encode()+data);sys.stdout.buffer.flush()
