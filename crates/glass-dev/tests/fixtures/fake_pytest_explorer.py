"""Offline collector/runner used through python -m pytest by native TUI tests."""
import json
import pathlib
import sys
import time

root = pathlib.Path.cwd()
args = sys.argv[1:]
with (root / "test-explorer-requests.jsonl").open("a") as log:
    log.write(json.dumps(args) + "\n")
if "--collect-only" in args:
    print("tests/test_sample.py::test_first")
    print("tests/test_sample.py::test_second[param]")
    sys.exit(0)
if (root / ".fake-slow").exists():
    time.sleep(60)
if (root / ".fake-pass").exists():
    print("selected case PASSED")
    sys.exit(0)
print("selected case FAILED: fixture assertion details")
sys.exit(1)
