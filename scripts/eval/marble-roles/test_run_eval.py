import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import run_eval


class HostTests(unittest.TestCase):
    def test_token_file_adds_bearer_authorization_header(self):
        with tempfile.TemporaryDirectory() as directory:
            token_file = Path(directory) / "token"
            token_file.write_text("test-token\n")
            with patch("run_eval.urllib.request.urlopen") as urlopen:
                urlopen.return_value.__enter__.return_value.read.return_value = b"{}"

                run_eval.Host("http://127.0.0.1:4790", token_file).call("GET", "/api/state")

                request = urlopen.call_args.args[0]
                self.assertEqual(request.get_header("Authorization"), "Bearer test-token")

    def test_without_token_file_sends_no_authorization_header(self):
        with patch("run_eval.urllib.request.urlopen") as urlopen:
            urlopen.return_value.__enter__.return_value.read.return_value = b"{}"

            run_eval.Host("http://127.0.0.1:4790").call("GET", "/api/state")

            request = urlopen.call_args.args[0]
            self.assertIsNone(request.get_header("Authorization"))


def tool(name, status="ok"):
    return {"kind": "tool", "text": f"{name} · {status}"}


class ScoreTests(unittest.TestCase):
    def case(self, case_id):
        return next(case for case in run_eval.CASES if case["id"] == case_id)

    def test_a_screenshot_only_passes_once_it_is_attached_to_a_reply(self):
        rows = [tool("desktop_screenshot"), {"kind": "assistant", "text": "I took a screenshot."}]
        self.assertFalse(run_eval.score(self.case("screenshot"), "marble", rows)["pass"])
        rows[1]["attachments"] = [{"name": "desktop.png", "mediaType": "image/png", "isImage": True}]
        self.assertTrue(run_eval.score(self.case("screenshot"), "marble", rows)["pass"])

    def test_a_raw_provider_alias_fails_the_case(self):
        rows = [tool("glass_tool_0"), {"kind": "assistant", "text": "See https://example.com/a"}]
        result = run_eval.score(self.case("reverse-split"), "lead", rows)
        self.assertFalse(result["clean"])

    def test_finance_answers_the_finance_question_itself(self):
        rows = [{"kind": "assistant", "text": "A 1-for-10 split divides your shares by ten and multiplies the per-share basis by ten."}]
        self.assertTrue(run_eval.score(self.case("ask-finance"), "finance", rows)["pass"])
        self.assertFalse(run_eval.score(self.case("ask-finance"), "researcher", rows)["pass"])

    def test_pebbles_need_three_cited_sources(self):
        rows = [tool("subagent"), {"kind": "assistant", "text": "https://a.example https://b.example"}]
        self.assertFalse(run_eval.score(self.case("pebbles"), "researcher", rows)["pass"])
        rows[1]["text"] += " https://c.example"
        self.assertTrue(run_eval.score(self.case("pebbles"), "researcher", rows)["pass"])


if __name__ == "__main__":
    unittest.main()


class CaseRowsTests(unittest.TestCase):
    def test_delegated_worker_tools_count_for_the_delegating_chat(self):
        transcript = [
            {"conversationId": "lead-chat", "taskId": "lead-task", "kind": "user"},
            {"conversationId": "lead-chat", "taskId": "lead-task", "kind": "tool",
             "text": "glass.marble.delegate · ok"},
            {"conversationId": "everyone", "taskId": "lead-task", "kind": "handoff",
             "handoff": {"workerTaskId": "researcher-task"}},
            {"conversationId": "researcher-chat", "taskId": "researcher-task",
             "kind": "tool", "text": "web_search · ok"},
            {"conversationId": "other-chat", "taskId": "unrelated", "kind": "tool",
             "text": "web_fetch · ok"},
        ]

        rows = run_eval.case_rows(transcript, "lead-chat")

        names = [run_eval.tool_name(row) for row in rows if row["kind"] == "tool"]
        self.assertEqual(names, ["glass.marble.delegate", "web_search"])
