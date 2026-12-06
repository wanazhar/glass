#!/usr/bin/env python3
"""Stateful offline PR actions fixture. Never connects to GitHub."""
import json,pathlib,sys,runpy
root=pathlib.Path.cwd();args=sys.argv[1:]
path=root/'.fake-gh-lifecycle.json'
s=json.loads(path.read_text()) if path.exists() else dict(title='Native review fixture',body='Review this change from the terminal.',draft=True,state='open',merged=False,revision=0,number=7,base='main')
head=(root/'.fake-gh-head').read_text().strip() if (root/'.fake-gh-head').exists() else 'a'*40
endpoint=next((a for a in args if a.startswith('repos/')),None)
payload=json.loads(pathlib.Path(args[args.index('--input')+1]).read_text()) if '--input' in args else None
method=args[args.index('--method')+1] if '--method' in args else 'GET'
result=None;handled=True
if args[:2]==['pr','view'] or args[:2]==['pr','list']:
    pull=dict(number=s['number'],title=s['title'],body=s['body'],headRefOid=head,headRefName='topic',baseRefName=s['base'],baseRefOid='c'*40,url='https://github.com/test-owner/test-repo/pull/7',state=s['state'].upper(),statusCheckRollup=[dict(name='fixture-ci',status='COMPLETED',conclusion='SUCCESS')])
    result=[pull] if args[1]=='list' and s['state']=='open' else ([] if args[1]=='list' else pull)
elif method=='GET' and endpoint=='repos/test-owner/test-repo':
    result=dict(default_branch='main',allow_merge_commit=True,allow_squash_merge=True,allow_rebase_merge=True)
elif method=='GET' and endpoint and '/git/ref/heads/' in endpoint:
    result=dict(object=dict(sha='c'*40 if endpoint.endswith('/main') else head))
elif method=='GET' and endpoint==f"repos/test-owner/test-repo/pulls/{s['number']}":
    result=dict(number=s['number'],node_id='PR_fixture',title=s['title'],body=s['body'],draft=s['draft'],state=s['state'],merged=s['merged'],updated_at=str(s['revision']),head=dict(sha=head),base=dict(sha='c'*40,ref=s['base']),mergeable_state='blocked' if (root/'.fake-gh-blocked').exists() else 'clean')
elif payload is not None and (endpoint or 'graphql' in args):
    with (root/'.fake-gh-actions').open('a') as f:f.write(json.dumps(dict(method=method,endpoint=endpoint or 'graphql',body=payload))+'\n')
    if 'graphql' in args:
        s['draft']='convertPullRequestToDraft' in payload['query'];result=dict(data=dict(changed=dict(pullRequest=dict(id='PR_fixture',isDraft=s['draft']))))
    elif endpoint.endswith('/merge'):
        assert payload['sha']==head
        s.update(merged=True,state='closed');result=dict(merged=True,sha=head)
    elif endpoint.endswith('/requested_reviewers'):
        s['reviewers']=payload;result=dict(users=[dict(login=n) for n in payload['reviewers']])
    elif method=='POST':
        s.update(title=payload['title'],body=payload['body'],base=payload['base'],draft=payload['draft'],state='open',merged=False,number=8);result=dict(number=8,html_url='https://github.com/test-owner/test-repo/pull/8')
    else:
        s.update({k:v for k,v in payload.items() if k in ('title','body','base','state')});result=dict(number=s['number'])
    s['revision']+=1;path.write_text(json.dumps(s))
else:handled=False
if handled:
    with (root/'.fake-gh-requests').open('a') as f:f.write(json.dumps(args)+'\n')
    print(json.dumps(result))
else:runpy.run_path(str(pathlib.Path(__file__).with_name('base-gh.py')),run_name='__main__')
