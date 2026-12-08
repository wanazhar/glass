#!/bin/sh
# Validates the jQuery native-engine regression test honestly: builds the
# content worker through the test itself and fails unless exactly one test
# ran — a filter matching zero tests is never green here.
set -eu
output=$(cargo test -p glass-browser-core --features native-engine jquery_page_executes_and_drives_the_dom --locked 2>&1) || {
    echo "$output"
    echo "jquery native-engine test FAILED"
    exit 1
}
echo "$output"
if ! printf '%s' "$output" | grep -q 'test result: ok. 1 passed'; then
    echo "expected exactly 1 passing test — a filter that runs 0 tests is not green" >&2
    exit 1
fi
