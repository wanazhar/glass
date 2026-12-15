#!/usr/bin/env python3
"""Offline stand-in for `glass-core runtime`.

Speaks the documented newline-delimited JSON-RPC 2.0 host runtime so Glass Dev's
resident harness adapter can be exercised without a provider account, a model
call, or a network. It mirrors the real engine's ordering:

* `initialize` reports protocol v2 with negotiated mixed tool ownership.
* `auth/status` reports Core's `credentialReady` provider-readiness field.
* `session/new` returns a fixed session id.
* `turn/prompt` emits `turn_start`, requests exactly one host tool, waits for
  the host result, streams text, and only then answers the prompt request.

Usage: `python3 fake_glass_core_runtime.py runtime` (the `runtime` argument is
accepted and ignored so the fixture matches the real argv shape).
"""

from __future__ import annotations

import json
import os
import re
import select
import sys
import threading
import time

SESSION_ID = "fixture-session"
STORAGE_DIR = None
MODE = "mixed"
TURN_COUNT = 0
SUBAGENT_ID = "fixture-child-session"
SUBAGENT_TASK_ID = "fixture-child-task"
SUBAGENT_CALL_ID = "fixture-parent-call"
SUBAGENT_FIRST_OUTPUT = "CHILD_OUTPUT_FIRST_CHUNK\n"
SUBAGENT_OUTPUT = (
    SUBAGENT_FIRST_OUTPUT
    + ("x" * (16 * 1024 - len(SUBAGENT_FIRST_OUTPUT)))
    + "\nCHILD_OUTPUT_SECOND_CHUNK"
)
SEND_LOCK = threading.Lock()


def log_request(method: str, params: dict) -> None:
    if STORAGE_DIR is None:
        return
    with open(os.path.join(STORAGE_DIR, "fixture-requests.jsonl"), "a", encoding="utf-8") as log:
        log.write(json.dumps({"method": method, "params": params}, separators=(",", ":")) + "\n")
    workspace_log = os.path.join(os.getcwd(), ".glass", "e2e-core-requests.jsonl")
    if os.path.exists(os.path.join(os.getcwd(), ".glass", "e2e-core-request-log")):
        with open(workspace_log, "a", encoding="utf-8") as log:
            log.write(json.dumps({"method": method, "params": params}, separators=(",", ":")) + "\n")


def send(message: dict) -> None:
    with SEND_LOCK:
        sys.stdout.write(json.dumps(message, separators=(",", ":")) + "\n")
        sys.stdout.flush()


def reply(identifier, result: dict) -> None:
    send({"jsonrpc": "2.0", "id": identifier, "result": result})


def event(kind: str, data: dict, turn: str) -> None:
    send(
        {
            "jsonrpc": "2.0",
            "method": "runtime/event",
            "params": {"sessionId": SESSION_ID, "turnId": turn, "type": kind, "data": data},
        }
    )


def request_tool(call_id: str, name: str, arguments: dict) -> dict:
    """Send one host tool request and return the matching result object."""
    frame_id = f"host:{SESSION_ID}:1:{call_id}"
    send(
        {
            "jsonrpc": "2.0",
            "id": frame_id,
            "method": "tool/execute",
            "params": {
                "sessionId": SESSION_ID,
                "turnId": "turn-1",
                "callId": call_id,
                "name": name,
                "arguments": arguments,
            },
        }
    )
    while True:
        line = sys.stdin.readline()
        if not line:
            raise SystemExit(0)
        line = line.strip()
        if not line:
            continue
        message = json.loads(line)
        if message.get("id") == frame_id and "method" not in message:
            return message.get("result", {})


def run_browser_flow(identifier, params: dict, turn: str) -> None:
    """Exercise Glass's real browser integration router without a provider."""
    text = str(params.get("text", ""))
    urls = re.findall(r"http://127\.0\.0\.1:\d+/[^\s]+", text)
    oversized_url = next((url.rstrip(".,") for url in urls if "/oversized" in url), None)
    fixture_url = next((url.rstrip(".,") for url in urls if "/fixture.html" in url), None)
    if not oversized_url or not fixture_url:
        raise ValueError("browser-flow prompt must include local oversized and fixture URLs")

    calls = [
        ("browser-start", "glass.browser.start", {"backend": "native"}),
        (
            "browser-navigate-oversized",
            "glass.browser.navigate",
            {"url": oversized_url, "timeoutSeconds": 30},
        ),
        (
            "browser-navigate-recovery",
            "glass.browser.navigate",
            {"url": fixture_url, "timeoutSeconds": 30},
        ),
        ("browser-observe-before-click", "glass.browser.observe", {}),
        (
            "browser-act-click",
            "glass.browser.act",
            {"action": "click", "target": "role=link[name=Open fixture link]"},
        ),
        ("browser-observe-after-click", "glass.browser.observe", {}),
        ("browser-stop", "glass.browser.stop", {}),
    ]
    results_path = os.path.join(os.getcwd(), ".glass", "e2e-browser-flow-results.jsonl")
    for call_id, name, arguments in calls:
        event("tool_start", {"callId": call_id, "name": name}, turn)
        result = request_tool(call_id, name, arguments)
        if os.path.exists(os.path.join(os.getcwd(), ".glass", "e2e-browser-flow")):
            with open(results_path, "a", encoding="utf-8") as log:
                log.write(
                    json.dumps(
                        {
                            "name": name,
                            "isError": bool(result.get("isError")),
                            "text": result.get("text", ""),
                        },
                        separators=(",", ":"),
                    )
                    + "\n"
                )
        event(
            "tool_end",
            {"callId": call_id, "name": name, "isError": bool(result.get("isError"))},
            turn,
        )
    event("text", {"text": "browser fixture flow complete"}, turn)
    event("usage", {"input": 1, "output": 1}, turn)
    event("settled", {"reason": "completed"}, turn)
    reply(identifier, {"sessionId": SESSION_ID, "settled": True})


def run_turn(identifier, params: dict) -> None:
    global TURN_COUNT
    TURN_COUNT += 1
    text = str(params.get("text", ""))
    turn = f"turn-{TURN_COUNT}"
    event("turn_start", {}, turn)
    if MODE == "subagents-viewer":
        if TURN_COUNT == 1:
            parent_text = "\n".join(
                ["PARENT_TOP_SENTINEL"]
                + [f"parent transcript line {index:02d}" for index in range(64)]
                + ["PARENT_BOTTOM_SENTINEL"]
            )
            event("text", {"text": parent_text}, turn)
            event("settled", {"reason": "completed"}, turn)
            reply(identifier, {"sessionId": SESSION_ID, "settled": True})
            return

        gate_root = os.path.join(os.getcwd(), ".glass")

        def wait_for_gate(name: str) -> None:
            deadline = time.monotonic() + 30
            marker = os.path.join(gate_root, name)
            while not os.path.exists(marker):
                if time.monotonic() >= deadline:
                    raise TimeoutError(f"timed out waiting for {name}")
                time.sleep(0.02)

        with open(os.path.join(gate_root, "e2e-subagents-turn-started"), "w", encoding="utf-8") as marker:
            marker.write("started")
        event(
            "tool_start",
            {
                "callId": SUBAGENT_CALL_ID,
                "name": "run_subagents",
                "title": "Delegate the focused parser review",
            },
            turn,
        )
        wait_for_gate("e2e-subagents-open-release")
        event(
            "subagent",
            {
                "kind": "started",
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": SUBAGENT_ID,
                "seq": 1,
                "state": "running",
                "readOnly": True,
                "startedAtMs": 1,
                "taskText": "Inspect the parser branch and report the focused contract result.",
            },
            turn,
        )
        with open(os.path.join(gate_root, "e2e-subagents-child-started"), "w", encoding="utf-8") as marker:
            marker.write("started")
        wait_for_gate("e2e-subagents-detail-release")
        event(
            "subagent",
            {
                "kind": "tool_start",
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": SUBAGENT_ID,
                "seq": 2,
                "callId": "fixture-child-tool-call",
                "toolName": "bash",
            },
            turn,
        )
        event(
            "subagent",
            {
                "kind": "text",
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": SUBAGENT_ID,
                "seq": 3,
                "text": "LIVE_CHILD_TEXT_SENTINEL",
            },
            turn,
        )
        with open(os.path.join(gate_root, "e2e-subagents-live-started"), "w", encoding="utf-8") as marker:
            marker.write("started")
        wait_for_gate("e2e-subagents-watcher-release")
        event(
            "subagent",
            {
                "kind": "text",
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": SUBAGENT_ID,
                "seq": 4,
                "text": "LIVE_CHILD_WATCHER_TEXT_SENTINEL",
            },
            turn,
        )
        with open(os.path.join(gate_root, "e2e-subagents-watcher-started"), "w", encoding="utf-8") as marker:
            marker.write("started")
        wait_for_gate("e2e-subagents-finish-release")
        event(
            "subagent",
            {
                "kind": "tool_end",
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": SUBAGENT_ID,
                "seq": 5,
                "callId": "fixture-child-tool-call",
                "toolName": "bash",
                "summary": "fixture output ready",
                "text": "LIVE_TOOL_END_SENTINEL",
                "isError": False,
            },
            turn,
        )
        event(
            "subagent",
            {
                "kind": "finished",
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "taskIndex": 0,
                "taskCount": 1,
                "childSessionId": SUBAGENT_ID,
                "seq": 6,
                "state": "completed",
                "finishedAtMs": 2,
                "result": "The focused contract check passed; the parser branch preserves expected behavior.",
            },
            turn,
        )
        with open(os.path.join(gate_root, "e2e-subagents-finish-emitted"), "w", encoding="utf-8") as marker:
            marker.write("emitted")
        event("settled", {"reason": "completed"}, turn)
        reply(identifier, {"sessionId": SESSION_ID, "settled": True})
        with open(os.path.join(gate_root, "e2e-subagents-parent-settled"), "w", encoding="utf-8") as marker:
            marker.write("settled")
        return
    if MODE in (
        "secret-input",
        "secret-input-cancel",
        "secret-input-expiring",
        "secret-input-core-cancel",
    ):
        request_id = "human-secret-fixture"
        lifetime_ms = 1_500 if MODE == "secret-input-expiring" else 60_000
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "human/input/request",
            "params": {
                "sessionId": SESSION_ID,
                "turnId": turn,
                "kind": "secret",
                "purpose": "fixture login",
                "destination": "https://example.test",
                "tool": "web_secret_request",
                "operation": "fixture",
                "expiresAtMs": int(time.time() * 1000) + lifetime_ms,
                "maxBytes": 4096,
            },
        })
        if MODE == "secret-input-core-cancel":
            send({
                "jsonrpc": "2.0",
                "method": "human/input/cancel",
                "params": {"sessionId": "wrong-session", "requestId": request_id},
            })
            event("text", {"text": "wrong-session cancellation ignored"}, turn)
            send({
                "jsonrpc": "2.0",
                "method": "human/input/cancel",
                "params": {"sessionId": SESSION_ID, "requestId": "wrong-request-id"},
            })
            event("text", {"text": "wrong-id cancellation ignored"}, turn)
            send({
                "jsonrpc": "2.0",
                "method": "human/input/cancel",
                "params": {"sessionId": SESSION_ID, "requestId": request_id},
            })
            event("text", {"text": "secret request cancelled"}, turn)
            event("settled", {"reason": "completed"}, turn)
            reply(identifier, {"sessionId": SESSION_ID, "settled": True})
            return
        line = sys.stdin.readline()
        if not line:
            raise SystemExit(0)
        answer = json.loads(line)
        if answer.get("id") != request_id or "method" in answer:
            raise ValueError("secret input response did not match its live request")
        result = answer.get("result", {})
        status = result.get("status")
        if status not in ("answered", "cancelled"):
            raise ValueError("secret input response did not answer or cancel the request")
        secret_matches = (
            status == "answered"
            and result.get("secret") == "offline-secret-sentinel"
        )
        if STORAGE_DIR is not None:
            with open(
                os.path.join(STORAGE_DIR, "fixture-secret-results.jsonl"),
                "a",
                encoding="utf-8",
            ) as log:
                log.write(json.dumps({
                    "requestId": request_id,
                    "status": status,
                    "secretMatchesSentinel": secret_matches,
                }, separators=(",", ":")) + "\n")
        # The sentinel is deliberately never recorded or echoed by the fixture.
        event("text", {"text": "secret request completed"}, turn)
        event("settled", {"reason": "completed"}, turn)
        reply(identifier, {"sessionId": SESSION_ID, "settled": True})
        return
    if MODE in ("approval-input", "approval-input-expiring"):
        request_id = "human-approval-fixture"
        operation = {
            "command": "git push origin fixture-branch",
            "cwd": ".",
            "permission": "use_default",
        }
        review = (
            "**Paused" + "\n\n"
            + "This command writes outside the checkout." + "\n\n"
            + "## Exact bash operation" + "\n```json\n"
            + json.dumps(operation, indent=2)
            + "\n```" + "\n\nAllowing runs this one operation; denial grants nothing."
        )
        send({
            "jsonrpc": "2.0",
            "id": request_id,
            "method": "human/input/request",
            "params": {
                "sessionId": SESSION_ID,
                "turnId": turn,
                "kind": "approval",
                "tool": "bash",
                "operation": operation,
                "reason": "This command writes outside the checkout.",
                "category": "send_as_user",
                "review": review,
                "expiresAtMs": int(time.time() * 1000) + (100 if MODE == "approval-input-expiring" else 60_000),
            },
        })
        line = sys.stdin.readline()
        if not line:
            raise SystemExit(0)
        answer = json.loads(line)
        if answer.get("id") != request_id or "method" in answer:
            raise ValueError("approval response did not match its live request")
        result = answer.get("result", {})
        status = result.get("status")
        if status not in ("answered", "cancelled"):
            raise ValueError("approval response did not answer or cancel the request")
        if status == "answered" and not isinstance(result.get("allow"), bool):
            raise ValueError("approval answer must carry a boolean allow decision")
        if STORAGE_DIR is not None:
            with open(
                os.path.join(STORAGE_DIR, "fixture-approval-results.jsonl"),
                "a",
                encoding="utf-8",
            ) as log:
                log.write(json.dumps({
                    "requestId": request_id,
                    "status": status,
                    "allow": result.get("allow"),
                    "turnId": turn,
                }, separators=(",", ":")) + "\n")
        event("text", {"text": "approval request completed"}, turn)
        event("settled", {"reason": "completed"}, turn)
        reply(identifier, {"sessionId": SESSION_ID, "settled": True})
        return
    if MODE == "browser-flow":
        run_browser_flow(identifier, params, turn)
        return
    if MODE in ("cancel-gated", "cancel-unconfirmed") and "cancel-gated-turn" in text:
        gate_root = os.path.join(os.getcwd(), ".glass")
        with open(
            os.path.join(gate_root, "e2e-core-cancel-gated-started"), "w", encoding="utf-8"
        ) as marker:
            marker.write("started")
        with open(
            os.path.join(gate_root, "e2e-core-cancel-gated-pid"), "w", encoding="utf-8"
        ) as marker:
            marker.write(str(os.getpid()))
        while True:
            line = sys.stdin.readline()
            if not line:
                raise SystemExit(0)
            try:
                incoming = json.loads(line)
            except json.JSONDecodeError:
                continue
            if incoming.get("method") != "turn/cancel":
                continue
            cancel_id = incoming.get("id")
            cancel_params = incoming.get("params", {})
            log_request("turn/cancel", cancel_params)
            if cancel_params.get("sessionId") != SESSION_ID:
                send({"jsonrpc": "2.0", "id": cancel_id, "error": {"code": -32602, "message": "wrong session"}})
                continue
            if MODE == "cancel-unconfirmed":
                continue
            reply(cancel_id, {"accepted": True, "applies": "before_next_request_or_tool"})
            event("settled", {"reason": "cancelled"}, turn)
            reply(identifier, {"sessionId": SESSION_ID, "settled": True})
            return
    exercise_conversation_projection = "offline prompt round trip" in text
    if exercise_conversation_projection:
        event("reasoning", {"text": "fixture reasoning must remain internal"}, turn)
    gate_root = os.path.join(os.getcwd(), ".glass")
    if "issue64-task-recovery-prompt" in text:
        if os.path.exists(os.path.join(gate_root, "e2e-core-task-recovery-gate")):
            with open(
                os.path.join(gate_root, "e2e-core-task-recovery-pid"), "w", encoding="utf-8"
            ) as marker:
                marker.write(str(os.getpid()))
            with open(
                os.path.join(gate_root, "e2e-core-task-recovery-started"), "w", encoding="utf-8"
            ) as marker:
                marker.write("started")
            deadline = time.monotonic() + 30
            while not os.path.exists(os.path.join(gate_root, "e2e-core-task-recovery-release")):
                if time.monotonic() >= deadline:
                    raise TimeoutError("timed out waiting for task recovery test release")
                time.sleep(0.02)
        if os.path.exists(os.path.join(gate_root, "e2e-core-task-recovery-resumed")):
            with open(
                os.path.join(gate_root, "e2e-core-task-recovery-resumed-pid"),
                "w",
                encoding="utf-8",
            ) as marker:
                marker.write(str(os.getpid()))
            if os.path.exists(
                os.path.join(gate_root, "e2e-core-task-recovery-resume-gate")
            ):
                with open(
                    os.path.join(gate_root, "e2e-core-task-recovery-resume-started"),
                    "w",
                    encoding="utf-8",
                ) as marker:
                    marker.write("started")
                deadline = time.monotonic() + 30
                while not os.path.exists(
                    os.path.join(gate_root, "e2e-core-task-recovery-resume-release")
                ):
                    if time.monotonic() >= deadline:
                        raise TimeoutError("timed out waiting for resumed task test release")
                    time.sleep(0.02)
    if "active-run-queue-target" in text and os.path.exists(
        os.path.join(gate_root, "e2e-core-active-steer")
    ):
        with open(
            os.path.join(gate_root, "e2e-core-active-steer-pid"), "w", encoding="utf-8"
        ) as marker:
            marker.write(str(os.getpid()))
        with open(
            os.path.join(gate_root, "e2e-core-active-steer-started"), "w", encoding="utf-8"
        ) as marker:
            marker.write("started")
        deadline = time.monotonic() + 30
        while not os.path.exists(os.path.join(gate_root, "e2e-core-active-steer-release")):
            if time.monotonic() >= deadline:
                raise TimeoutError("timed out waiting for active queue steering test release")
            readable, _, _ = select.select([sys.stdin], [], [], 0.02)
            if not readable:
                continue
            line = sys.stdin.readline()
            if not line:
                raise SystemExit(0)
            try:
                incoming = json.loads(line)
            except json.JSONDecodeError:
                continue
            if incoming.get("method") == "turn/steer":
                steer_params = incoming.get("params") or {}
                log_request("turn/steer", steer_params)
                reply(incoming.get("id"), {"accepted": True})
                with open(
                    os.path.join(gate_root, "e2e-core-active-steer-received"),
                    "w",
                    encoding="utf-8",
                ) as marker:
                    marker.write(json.dumps(steer_params, separators=(",", ":")))
    gate_tag = next((tag for tag in ("alpha-job", "beta-job", "gamma-job") if tag in text), None)
    if "live-response-crash-window" in text and os.path.exists(
        os.path.join(gate_root, "e2e-core-recovery-gate")
    ):
        with open(
            os.path.join(gate_root, "e2e-core-recovery-pid"), "w", encoding="utf-8"
        ) as marker:
            marker.write(str(os.getpid()))
        with open(
            os.path.join(gate_root, "e2e-core-recovery-started"), "w", encoding="utf-8"
        ) as marker:
            marker.write("started")
        deadline = time.monotonic() + 30
        while not os.path.exists(os.path.join(gate_root, "e2e-core-recovery-release")):
            if time.monotonic() >= deadline:
                raise TimeoutError("timed out waiting for recovery test release")
            time.sleep(0.02)
    if gate_tag and os.path.exists(os.path.join(gate_root, "e2e-core-concurrency")):
        with open(os.path.join(gate_root, f"e2e-core-started-{gate_tag}"), "w", encoding="utf-8") as marker:
            marker.write("started")
        deadline = time.monotonic() + 30
        while not os.path.exists(os.path.join(gate_root, f"e2e-core-release-{gate_tag}")):
            if time.monotonic() >= deadline:
                raise TimeoutError(f"timed out waiting to release {gate_tag}")
            time.sleep(0.02)
    if "write" in text:
        result = request_tool(
            "call-write",
            "glass.git.commit",
            {"path": "notes.md", "content": "fixture\n"},
        )
    else:
        result = request_tool(
            "call-read",
            "glass.workspace.list",
            {},
        )
    tool_error = bool(result.get("isError"))
    event(
        "tool_end",
        {"callId": "call-write" if "write" in text else "call-read", "isError": tool_error},
        turn,
    )
    if exercise_conversation_projection:
        event("text", {"text": "handled "}, turn)
        event("text", {"text": text.strip() or "the request"}, turn)
    else:
        event("text", {"text": f"handled {text.strip() or 'the request'}"}, turn)
    event("usage", {"input": 12, "output": 8}, turn)
    event("settled", {"reason": "completed"}, turn)
    reply(identifier, {"sessionId": SESSION_ID, "settled": True})
    if gate_tag and os.path.exists(os.path.join(gate_root, "e2e-core-concurrency")):
        with open(os.path.join(gate_root, f"e2e-core-completed-{gate_tag}"), "w", encoding="utf-8") as marker:
            marker.write("completed")


def main() -> None:
    global STORAGE_DIR, MODE, SESSION_ID
    # Glass appends `runtime` to every engine invocation. Ignore that command
    # argument when no fixture mode was explicitly supplied.
    mode = sys.argv[1] if len(sys.argv) > 1 and sys.argv[1] != "runtime" else "mixed"
    MODE = mode
    if mode == "stderr-probe":
        print("GLASS_CORE_STDERR_PROBE", file=sys.stderr, flush=True)
    if mode == "managed-worktree" or os.path.exists(os.path.join(os.getcwd(), ".glass", "e2e-core-unique-session-ids")):
        SESSION_ID = f"fixture-session-{os.getpid()}"
    runtime_version = "0.1.0" if mode == "older-version-v2" else "0.3.14"
    for line in sys.stdin:
        line = line.strip()
        if not line:
            continue
        try:
            message = json.loads(line)
        except json.JSONDecodeError:
            continue
        method = message.get("method")
        identifier = message.get("id")
        params = message.get("params") or {}
        if method != "shutdown":
            log_request(method, params)
        if method == "initialize":
            STORAGE_DIR = params.get("storageDir")
            if STORAGE_DIR:
                os.makedirs(STORAGE_DIR, exist_ok=True)
                with open(os.path.join(STORAGE_DIR, "fixture-runtime-pid"), "w", encoding="utf-8") as marker:
                    marker.write(str(os.getpid()))
                if mode.startswith("secret-input") or mode.startswith("approval-input") or mode in ("missing-masked-secret-input", "missing-action-approval"):
                    with open(
                        os.path.join(STORAGE_DIR, "fixture-secret-capabilities.json"),
                        "w",
                        encoding="utf-8",
                    ) as record:
                        record.write(json.dumps({
                            "requiredCapabilities": params.get("requiredCapabilities", []),
                            "maskedSecretInputAdvertised": mode != "missing-masked-secret-input",
                            "actionApprovalAdvertised": mode != "missing-action-approval",
                        }, separators=(",", ":")))
            if mode == "legacy-v1":
                send({
                    "jsonrpc": "2.0",
                    "id": identifier,
                    "error": {"code": -32602, "message": "protocolVersion must be 1"},
                })
                continue
            if params.get("protocolVersion") != 2:
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": identifier,
                        "error": {"code": -32602, "message": "protocolVersion must be 2"},
                    }
                )
                continue
            reply(
                identifier,
                {
                    "protocolVersion": 2,
                    "runtime": {"name": "glass-core", "version": runtime_version},
                    "capabilities": {"hostTools": True, "localTools": True, "mixedTools": mode != "missing-mixed", "maskedSecretInput": mode != "missing-masked-secret-input", "actionApproval": mode != "missing-action-approval", "steering": True, "cancel": True},
                    "limits": {"frameBytes": 1024 * 1024, "toolResultBytes": 512 * 1024},
                    "storageDir": params.get("storageDir"),
                },
            )
        elif method == "auth/status":
            reply(
                identifier,
                {
                    "credentialReady": True,
                    "requiresRefresh": False,
                    "provider": "fixture",
                    "model": "fixture-model",
                    "detail": "fixture provider configuration",
                },
            )
        elif method == "session/new":
            if mode == "slow-start":
                gate_root = os.path.join(os.getcwd(), ".glass")
                with open(os.path.join(gate_root, "e2e-core-handshake-started"), "w", encoding="utf-8") as marker:
                    marker.write("started")
                time.sleep(8)
            if mode == "native-only" or (
                mode == "managed-worktree" and "managed-tasks" in os.getcwd().split(os.sep)
            ):
                assert params.get("toolMode") == "local"
                assert params.get("tools") == []
                assert params.get("cwd") == os.getcwd()
            else:
                assert params.get("toolMode") == "mixed"
                assert params.get("tools") and all(
                    tool.get("name", "").startswith("glass.") for tool in params["tools"]
                )
                assert not any(tool.get("name") == "glass.file.read" for tool in params["tools"])
            assert not any(
                key in params for key in ("provider", "baseUrl", "connection", "apiKeyEnv", "apiKey")
            )
            reply(identifier, {"sessionId": SESSION_ID})
        elif method == "session/resume":
            assert params.get("expectedToolMode") == "mixed"
            if mode == "missing-session":
                send({"jsonrpc": "2.0", "id": identifier, "error": {"code": -32000, "message": "session not found"}})
                continue
            # The real engine returns the stored id. The fixture prefixes it so
            # a test can tell resume apart from a fresh session/new.
            resumed = params.get("sessionId", SESSION_ID)
            preserve_resume_id = os.path.exists(
                os.path.join(os.getcwd(), ".glass", "e2e-core-preserve-resume-session")
            )
            if mode == "resume-mismatch":
                resumed = "different-session"
            elif mode == "mixed" and not preserve_resume_id and not params.get("sourcePath"):
                resumed = f"resumed-{resumed}"
            reply(identifier, {"sessionId": resumed})
        elif method == "session/name":
            reply(identifier, {})
        elif method == "session/tools":
            assert len(params["tools"]) <= 50
            reply(identifier, {})
        elif method == "session/configure":
            assert params.get("sessionId") == SESSION_ID
            reply(identifier, {})
        elif method == "session/list":
            # Mirrors the real shape: ascending page plus an optional cursor.
            reply(
                identifier,
                {
                    "sessions": [
                        {
                            "sessionId": SESSION_ID,
                            "sourceRef": os.path.join(STORAGE_DIR, f"{SESSION_ID}.jsonl"),
                            "open": True,
                            "name": "fixture",
                            "cwd": os.getcwd(),
                            "toolMode": "mixed",
                        },
                        {
                            "sessionId": "zz-legacy-host-session",
                            "open": False,
                            "name": "legacy host session",
                            "cwd": os.getcwd(),
                            "toolMode": "host",
                        },
                    ],
                    "nextAfterSessionId": None,
                },
            )
        elif method == "session/describe":
            reply(
                identifier,
                {
                    "sessionId": "different-session" if mode == "describe-mismatch" else params.get("sessionId", SESSION_ID),
                    "cwd": os.path.join(os.getcwd(), "..") if mode == "wrong-cwd" else os.getcwd(),
                    "toolMode": "host" if mode == "wrong-tool-mode" else "mixed",
                    "provider": "anthropic",
                    "model": "claude-opus-4",
                    "maxTokens": 8192,
                    "imageInput": True,
                    "reasoningBudget": 2048,
                    "instructions": "must-not-be-copied",
                    "apiKeyEnv": "FIXTURE_SECRET_ENV",
                },
            )
        elif method == "session/entries":
            assert params.get("sessionId") == SESSION_ID
            if mode == "endless-empty-entries":
                reply(identifier, {
                    "entries": [],
                    "cursor": params.get("cursor", 0) + 1,
                    "hasMore": True,
                })
            elif params.get("cursor", 0) > 0:
                reply(identifier, {"entries": [], "cursor": params["cursor"], "hasMore": False})
            else:
                reply(identifier, {
                    "entries": [
                        {"entryId": f"{SESSION_ID}@0", "cursor": 10, "record": {"k": "user", "t": "prior question"}, "truncatedFields": []},
                        {"entryId": f"{SESSION_ID}@10", "cursor": 20, "record": {"k": "assistant", "t": "prior answer"}, "truncatedFields": []},
                    ],
                    "cursor": 20,
                    "hasMore": False,
                })
        elif mode == "subagents-viewer" and method == "runtime/subagents/list":
            assert params.get("sessionId") == SESSION_ID
            gate_root = os.path.join(os.getcwd(), ".glass")
            finished = os.path.exists(os.path.join(gate_root, "e2e-subagents-finish-release"))
            reply(identifier, {
                "parentSessionId": SESSION_ID,
                "children": [{
                    "taskId": SUBAGENT_TASK_ID,
                    "parentSessionId": SESSION_ID,
                    "parentTurnId": "turn-2",
                    "parentCallId": SUBAGENT_CALL_ID,
                    "taskIndex": 0,
                    "taskCount": 1,
                    "childSessionId": SUBAGENT_ID,
                    "readOnly": True,
                    "state": "completed" if finished else "running",
                    "startedAtMs": 1,
                    "finishedAtMs": 2,
                    "lastSeq": 6 if finished else 3,
                    "handoff": {
                        "result": "The focused contract check passed; the parser branch preserves expected behavior.",
                        "evidence": "fixture output ready",
                    } if finished else None,
                }],
            })
        elif mode == "subagents-viewer" and method == "runtime/subagents/entries":
            assert params.get("sessionId") == SESSION_ID
            assert params.get("taskId") == SUBAGENT_TASK_ID
            assert params.get("parentCallId") == SUBAGENT_CALL_ID
            assert params.get("childSessionId") == SUBAGENT_ID
            assert params.get("limit") == 50
            if params.get("cursor", 0) > 0:
                reply(identifier, {"entries": [], "cursor": params["cursor"], "hasMore": False})
            else:
                reply(identifier, {
                    "taskId": SUBAGENT_TASK_ID,
                    "parentCallId": SUBAGENT_CALL_ID,
                    "childSessionId": SUBAGENT_ID,
                    "entries": [{
                        "entryId": f"{SUBAGENT_ID}@0",
                        "cursor": 64,
                        "record": {
                            "k": "bash",
                            "id": "fixture-child-tool-call",
                            "name": "bash",
                            "cmd": "printf fixture-child-output",
                            "out": "CHILD_OUTPUT_PREVIEW… [truncated]",
                            "code": 0,
                        },
                        "truncatedFields": [{"field": "out", "bytes": len(SUBAGENT_OUTPUT)}],
                    }],
                    "cursor": 64,
                    "hasMore": False,
                    "journalBytes": 64,
                })
        elif mode == "subagents-viewer" and method == "runtime/subagents/entry":
            assert params.get("sessionId") == SESSION_ID
            assert params.get("taskId") == SUBAGENT_TASK_ID
            assert params.get("parentCallId") == SUBAGENT_CALL_ID
            assert params.get("childSessionId") == SUBAGENT_ID
            assert params.get("entryId") == f"{SUBAGENT_ID}@0"
            assert params.get("field") == "out"
            offset = params.get("offset", 0)
            limit = params.get("limitBytes", 16 * 1024)
            end = min(offset + limit, len(SUBAGENT_OUTPUT))
            reply(identifier, {
                "taskId": SUBAGENT_TASK_ID,
                "parentCallId": SUBAGENT_CALL_ID,
                "childSessionId": SUBAGENT_ID,
                "entryId": f"{SUBAGENT_ID}@0",
                "field": "out",
                "text": SUBAGENT_OUTPUT[offset:end],
                "fieldBytes": len(SUBAGENT_OUTPUT),
                "recordKind": "bash",
                "customKind": None,
                "callId": "fixture-child-tool-call",
                "toolName": "bash",
                "nextOffset": end if end < len(SUBAGENT_OUTPUT) else None,
            })
        elif method == "models/list":
            assert params.get("sessionId") == SESSION_ID
            assert params.get("cursor") == 0
            reply(
                identifier,
                {
                    "provider": "anthropic",
                    "currentModel": "claude-opus-4",
                    "models": [
                        {"id": "claude-opus-4", "label": "Claude Opus 4"},
                        {"id": "claude-sonnet-4", "label": "claude-sonnet-4"},
                    ],
                    "nextCursor": None,
                },
            )
        elif method == "commands/list":
            assert params.get("sessionId") == SESSION_ID
            commands = [
                {"name": "status", "description": "View session status", "runtimeMode": "runtime", "presentationKind": "status"},
                {"name": "help", "description": "Show Core commands", "runtimeMode": "runtime", "presentationKind": "catalogue"},
                {"name": "compact", "description": "Compact the current session", "runtimeMode": "runtime", "presentationKind": "result"},
                {"name": "model", "description": "Select model", "runtimeMode": "interactive", "presentationKind": "picker"},
                {"name": "settings", "description": "Effective settings", "runtimeMode": "interactive", "presentationKind": "picker"},
                {"name": "history", "description": "Review session history", "runtimeMode": "interactive", "presentationKind": "unsupported"},
                {"name": "todo", "description": "Inspect task checklist", "runtimeMode": "interactive", "presentationKind": "unsupported"},
                {"name": "error", "description": "Fixture command error", "runtimeMode": "runtime", "presentationKind": "result"},
            ]
            if MODE == "many-commands":
                commands = [
                    {
                        "name": f"command-{index:02d}",
                        "description": (
                            "A detailed command description with several explanatory words "
                            * (1 + index % 4)
                        ).strip(),
                        "runtimeMode": "runtime" if index % 3 else "interactive",
                    }
                    for index in range(24)
                ]
            reply(identifier, {
                "source": "glass-core",
                "scope": "built-in actions",
                "completeBuiltinCatalogue": True,
                "commandPresentationVersion": 1,
                "commands": commands,
            })
        elif method == "commands/execute":
            assert params.get("sessionId") == SESSION_ID
            name = params.get("name")
            if name == "status":
                reply(identifier, {"name": "status", "text": "Glass Core · fixture · fixture-model · session fixture-session", "presentation": {"version": 1, "surface": "panel", "kind": "status", "title": "Glass Core status", "command": "status", "content": {"type": "text", "text": "Glass Core · fixture · fixture-model · session fixture-session"}, "actions": ["close", "search", "scroll"]}})
            elif name == "help":
                reply(identifier, {"name": "help", "text": "HELP_PANEL_MARKER\n/status  View session status\n/model  Select model", "presentation": {"version": 1, "surface": "panel", "kind": "catalogue", "title": "Glass Core commands", "command": "help", "content": {"type": "text", "text": "HELP_PANEL_MARKER\n/status  View session status\n/model  Select model"}, "actions": ["close", "search", "scroll"]}})
            elif name == "model":
                reply(identifier, {"name": "model", "requiresInteractive": True, "message": "Select a provider model in the Glass workspace picker.", "presentation": {"version": 1, "surface": "panel", "kind": "picker", "title": "Choose a provider model", "command": "model", "content": {"type": "text", "text": "Select a provider model in the Glass workspace picker."}, "actions": ["close", "search", "scroll"]}})
            elif name == "error":
                send({"jsonrpc": "2.0", "id": identifier, "error": {"code": -32000, "message": "fixture command failed"}})
            else:
                send({"jsonrpc": "2.0", "id": identifier, "error": {"code": -32000, "message": "unknown Glass Core command"}})
        elif method == "durable/taskGraph":
            tasks = [{
                "id": "generation-fixture-1",
                "conversation": "durable-fixture-session",
                "kind": "gc.generation",
                "version": 1,
                "owner": None,
                "background": False,
                "createdSequence": 12,
                "replay": "unsafe",
                "input": {"text": "fixture prompt must not appear in the TUI"},
                "inputDigest": "digest",
                "checkpoint": {"private": "fixture checkpoint"},
                "status": "running",
                "revision": 2,
                "on": [],
                "policy": "all_settled",
                "dueAtMs": 0,
                "outcome": None,
                "abortRequested": False,
            }]
            cursor = int(params.get("cursor") or 0) if isinstance(params, dict) else 0
            limit = int(params.get("limit") or len(tasks))
            page = tasks[cursor : cursor + limit] if cursor < len(tasks) else []
            reply(identifier, {
                "sequence": 17,
                "hasMore": cursor + len(page) < len(tasks),
                "tasks": page,
            })
        elif method == "durable/abort":
            assert params.get("taskId") == "generation-fixture-1"
            assert params.get("includeBackground") is True
            reply(identifier, {"accepted": True})
        elif method in ("turn/prompt", "turn/followUp"):
            if mode == "prompt-error":
                send(
                    {
                        "jsonrpc": "2.0",
                        "id": identifier,
                        "error": {
                            "code": -32000,
                            "message": "fixture provider detail that must not be shown",
                            "data": {"kind": "operation", "retryable": False},
                        },
                    }
                )
                continue
            if mode == "subagents-viewer":
                threading.Thread(target=run_turn, args=(identifier, params), daemon=True).start()
            else:
                run_turn(identifier, params)
        elif method == "turn/steer":
            reply(identifier, {"accepted": True})
        elif method == "turn/cancel":
            reply(identifier, {"accepted": False, "reason": "idle"})
        elif method == "shutdown":
            reply(identifier, {})
            return
        else:
            send(
                {
                    "jsonrpc": "2.0",
                    "id": identifier,
                    "error": {"code": -32601, "message": f"method not found: {method}"},
                }
            )


if __name__ == "__main__":
    main()
