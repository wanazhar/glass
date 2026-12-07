#!/usr/bin/env python3
"""Real-agent eval of every Marble role against a running Marble host.

Each case is a plain request that never names a tool. The runner opens a new
chat with one Marble, sends the request, waits until every task in the host
settles, then scores the chat's transcript:

* tools: the capability's tool ran in the chat, by that Marble or by the
  Marble it asked or handed the job to;
* rendered: the result reached the chat the way a person sees it, such as an
  image or chart attached to a reply, or cited links in the answer;
* clean: no raw provider alias (glass_tool_N) and no "No tool calls
  completed" text when tools ran.

A case passes when all three hold. Results are written as JSON and Markdown.

Usage:
  run_eval.py --host http://127.0.0.1:4790 --token-file ~/.marble-token \
      --out results/roles.json \
      [--role lead --role researcher] [--case screenshot] [--timeout 900]
"""

import argparse
import json
import re
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

CASES = [
    {
        "id": "screenshot",
        "prompt": "Take a screenshot of the desktop and show me.",
        "tools": [r"^glass\.screen\.capture$", r"^desktop_screenshot$", r"^browser.*screenshot"],
        "rendered": "image",
    },
    {
        "id": "reverse-split",
        "prompt": "Find today's reverse split ex-dates for US markets and cite your sources.",
        "tools": [r"^web_search$", r"^web_fetch$"],
        "rendered": "links",
    },
    {
        "id": "ask-finance",
        "prompt": "Ask Finance how a 1-for-10 reverse split changes a holder's share count and cost basis, then tell me.",
        "tools": [r"^glass\.marble\.(ask|handoff|delegate)$"],
        "rendered": "answer",
        # The asker's last reply carries Finance's answer, not just "asked".
        "expect": r"(?i)\bbasis\b",
        "self": "finance",
    },
    {
        "id": "chart",
        "prompt": "Make a bar chart of my spending: January 320, February 410, March 280.",
        "tools": [r"^glass\.chart\.create$"],
        "rendered": "chart",
    },
    {
        "id": "pebbles",
        "prompt": "Compare 3 independent sources on the latest stable Python release, using pebbles to check them in parallel, and cite all three.",
        "tools": [r"^subagent$"],
        "rendered": "links",
    },
]

RAW_ALIAS = re.compile(r"glass_tool_\d+")
LINK = re.compile(r"https?://[^\s)>\]]+")


class Host:
    def __init__(self, base, token_file=None):
        self.base = base.rstrip("/")
        self.token = token_file.read_text().strip() if token_file else None

    def call(self, method, path, body=None):
        data = json.dumps(body).encode() if body is not None else None
        headers = {"content-type": "application/json"}
        if self.token:
            headers["authorization"] = f"Bearer {self.token}"
        request = urllib.request.Request(
            self.base + path, data=data, method=method,
            headers=headers,
        )
        with urllib.request.urlopen(request, timeout=60) as response:
            return json.loads(response.read() or b"{}")

    def state(self):
        return self.call("GET", "/api/state")


def tool_name(row):
    return (row.get("text") or "").split(" · ")[0].strip()


def score(case, role, rows):
    tools = [row for row in rows if row.get("kind") == "tool"]
    names = [tool_name(row) for row in tools]
    replies = [row for row in rows if row.get("kind") == "assistant"]
    text = "\n".join(row.get("text") or "" for row in replies)
    attachments = [a for row in replies for a in row.get("attachments") or []]
    failed = [name for row, name in zip(tools, names) if (row.get("text") or "").endswith("failed")]
    if case.get("self") == role:
        used = bool(replies)
    else:
        # A required tool only counts when at least one call to it worked.
        used = any(
            re.search(p, name) and not (row.get("text") or "").endswith("failed")
            for p in case["tools"]
            for row, name in zip(tools, names)
        )
    kind = case["rendered"]
    if kind == "image":
        rendered = any(a.get("isImage") or str(a.get("mediaType", "")).startswith("image/") for a in attachments)
    elif kind == "chart":
        rendered = any("chart" in (a.get("name") or "") or "chart" in str(a.get("mediaType", "")) for a in attachments)
    elif kind == "links":
        rendered = len(set(LINK.findall(text))) >= (3 if case["id"] == "pebbles" else 1)
    else:
        last = (replies[-1].get("text") or "") if replies else ""
        rendered = len(last.strip()) > 40 and bool(re.search(case.get("expect", "."), last))
    everything = json.dumps(rows)
    clean = not RAW_ALIAS.search(everything) and not (
        tools and "No tool calls completed" in text
    )
    return {
        "tools": used,
        "rendered": rendered,
        "clean": clean,
        "pass": used and rendered and clean,
        "toolsRun": names,
        "failedTools": failed,
        "attachments": [a.get("name") for a in attachments],
        "reply": text[-600:],
    }


def case_rows(transcript, conversation):
    """This chat's rows plus the work it caused in other chats.

    A hand-off or delegated reply lands here, but the Marble that wrote it ran
    its tools in its own thread; credit them to this chat. Delegated workers
    run under their own task id, named by the hand-off row's workerTaskId.
    """
    own = [row for row in transcript if row.get("conversationId") == conversation]
    task_ids = {row.get("taskId") for row in own}
    while True:
        workers = {
            (row.get("handoff") or {}).get("workerTaskId")
            for row in transcript
            if row.get("taskId") in task_ids and isinstance(row.get("handoff"), dict)
        } - {None} - task_ids
        if not workers:
            break
        task_ids |= workers
    return own + [
        row for row in transcript
        if row.get("conversationId") != conversation and row.get("taskId") in task_ids
    ]


def run_case(host, role, case, timeout):
    created = host.call("POST", "/api/conversations", {"marbleId": role})
    conversation = (created.get("conversation") or created)["id"]
    started = time.time()
    while True:
        try:
            host.call("POST", "/api/turns", {"text": case["prompt"], "conversationId": conversation})
            break
        except urllib.error.HTTPError as error:
            # The Marble is still finishing an earlier turn; wait for its queue.
            if error.code != 409 or time.time() - started > timeout:
                raise
            time.sleep(10)
    rows = []
    settled = False
    while time.time() - started < timeout:
        time.sleep(5)
        state = host.state()
        transcript = state.get("transcript", [])
        own = [row for row in transcript if row.get("conversationId") == conversation]
        rows = case_rows(transcript, conversation)
        # Cases run one at a time, so any busy task is this case's work: an
        # asked Marble answering in its own chat, or the asker's follow-up.
        busy = [
            t for t in state.get("tasks", [])
            if t.get("status") in ("queued", "running", "waiting", "pending")
        ]
        done = not busy and any(row.get("kind") == "assistant" for row in rows) and time.time() - started > 15
        # Settled twice in a row, so a follow-up queued between polls counts.
        if done and settled:
            break
        settled = done
    result = score(case, role, rows)
    result.update({
        "role": role, "case": case["id"], "conversationId": conversation,
        "seconds": round(time.time() - started),
    })
    return result


def markdown(results):
    lines = ["| Role | Case | Pass | Tools ran | Rendered in chat | Seconds |", "| --- | --- | --- | --- | --- | --- |"]
    for r in results:
        lines.append(
            f"| {r['role']} | {r['case']} | {'pass' if r['pass'] else 'FAIL'} | "
            f"{', '.join(sorted(set(r['toolsRun']))) or '—'} | "
            f"{'yes' if r['rendered'] else 'no'}{' (' + ', '.join(r['attachments']) + ')' if r['attachments'] else ''} | {r['seconds']} |"
        )
    passed = sum(r["pass"] for r in results)
    lines.append("")
    lines.append(f"{passed} of {len(results)} cases passed.")
    return "\n".join(lines) + "\n"


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--host", default="http://127.0.0.1:4790")
    parser.add_argument("--token-file", type=Path, help="file containing the host bearer token")
    parser.add_argument("--out", required=True, type=Path)
    parser.add_argument("--role", action="append", help="marble id; default every Marble on the roster")
    parser.add_argument("--case", action="append", help="case id; default every case")
    parser.add_argument("--timeout", type=int, default=900)
    args = parser.parse_args()
    host = Host(args.host, args.token_file)
    roster = [m["id"] for m in host.state().get("prism", {}).get("marbles", [])]
    roles = args.role or roster
    cases = [c for c in CASES if not args.case or c["id"] in args.case]
    results = []
    for role in roles:
        for case in cases:
            result = run_case(host, role, case, args.timeout)
            print(f"{role:<11} {case['id']:<14} {'pass' if result['pass'] else 'FAIL'} {result['seconds']}s {sorted(set(result['toolsRun']))}", flush=True)
            results.append(result)
            args.out.parent.mkdir(parents=True, exist_ok=True)
            args.out.write_text(json.dumps(results, indent=2) + "\n")
            args.out.with_suffix(".md").write_text(markdown(results))
    return 0 if all(r["pass"] for r in results) else 1


if __name__ == "__main__":
    sys.exit(main())
