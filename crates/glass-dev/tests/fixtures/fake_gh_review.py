#!/usr/bin/env python3
"""Offline gh fixture. Records requests; never accesses the network."""
import json
import pathlib
import sys

root = pathlib.Path.cwd()
args = sys.argv[1:]
with (root / '.fake-gh-requests').open('a') as log:
    log.write(json.dumps(args) + '\n')
fields = dict(arg.split('=', 1) for arg in args if '=' in arg)
head_file = root / '.fake-gh-head'
head = head_file.read_text().strip() if head_file.exists() else 'a' * 40
pull = dict(number=7, title='Native review fixture', headRefOid=head,
            headRefName='topic', baseRefName='main', baseRefOid='c' * 40,
            url='https://github.com/test-owner/test-repo/pull/7',
            body='Review this change from the terminal.', state='OPEN',
            statusCheckRollup=[dict(name='fixture-ci', status='COMPLETED', conclusion='SUCCESS')])
patch = '@@ -1,2 +1,2 @@\n-old value\n+new value\n context'
comment = dict(databaseId=101, body='Please explain this line.\nSecond paragraph.', diffHunk=patch,
               author=dict(login='reviewer'))
thread = dict(id='thread-1', path='a.rs', line=1, diffSide='RIGHT',
              isResolved=(root / '.fake-gh-resolved').exists(), isOutdated=False,
              comments=dict(nodes=[comment], pageInfo=dict(hasNextPage=True, endCursor='comments-2')))
if args[:2] == ['auth', 'status']:
    sys.exit(0)
if args[:2] == ['pr', 'list']:
    result = [pull]
elif args[:2] == ['pr', 'view']:
    result = pull
elif args[:2] == ['api', 'graphql']:
    query = fields.get('query', '')
    if query.startswith('mutation'):
        if 'unresolveReviewThread' in query:
            (root / '.fake-gh-resolved').unlink(missing_ok=True)
        else:
            (root / '.fake-gh-resolved').touch()
        result = dict(data=dict(reviewThread=dict(thread=dict(id='thread-1'))))
    elif 'node(id:' in query:
        thread['pullRequest'] = dict(number=7, repository=dict(nameWithOwner='Test-Owner/Test-Repo'))
        thread['comments'] = dict(nodes=[dict(databaseId=102, body='Additional comment page.',
                                diffHunk=patch, author=dict(login='author'))],
                                pageInfo=dict(hasNextPage=False, endCursor=None))
        result = dict(data=dict(node=thread))
    else:
        threads = [thread] if fields.get('after') != 'threads-2' else []
        result = dict(data=dict(repository=dict(pullRequest=dict(headRefOid=head,
                      reviewThreads=dict(nodes=threads, pageInfo=dict(hasNextPage=bool(threads), endCursor='threads-2'))))))
elif args and args[0] == 'api' and '--method' in args:
    if '--input' in args:
        payload = json.loads(pathlib.Path(args[args.index('--input') + 1]).read_text())
        with (root / '.fake-gh-review-payloads').open('a') as log:
            log.write(json.dumps(payload) + '\n')
        if (root / '.fake-gh-fail-review').exists():
            print('fixture transport failed after sending', file=sys.stderr)
            sys.exit(1)
    result = dict(id=1000)
elif args and args[0] == 'api' and any('/files?' in arg for arg in args):
    if any('page=2' in arg for arg in args):
        result = [dict(filename='last.rs', status='added', patch='@@ -0,0 +1 @@\n+last file')]
    else:
        result = [dict(filename='a.rs', status='modified', patch=patch)]
        result += [dict(filename=f'generated/{i}.rs', status='added', patch='@@ -0,0 +1 @@\n+generated') for i in range(99)]
else:
    result = {}
print(json.dumps(result))
