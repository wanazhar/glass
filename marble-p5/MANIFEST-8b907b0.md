# Marble P5 design review

[PR #159](https://github.com/wanazhar/glass/pull/159) · [Evidence index](README.md)

## Unsigned Release IPA

[Download the IPA](GlassMarble-8b907b0.ipa)

GlassMarble 0.2.0 (9), from `8b907b0837a45cab833112f0793057908a23c38a`.

| Size | SHA-256 |
| ---: | --- |
| 2,427,676 bytes | `bce8d6d3a4f47b2d67748f5483b3a50a6d9039dd2bcd4631020bc301c682f692` |

The ZIP contains unsigned, executable arm64 iPhoneOS app and WidgetKit binaries. The app is `com.wanazhar.glassmarble` with `NSSupportsLiveActivities=true`. The extension is `com.wanazhar.glassmarble.LiveActivity`. The app embeds the full release revision.

## Local validation

- `cargo fmt --all -- --check` and `git diff --check 198e346..HEAD`.
- `cargo test -p glass-marble --locked -- --test-threads=4` and `cargo clippy -p glass-marble --all-targets --all-features --locked -- -D warnings`.
- `RUST_MIN_STACK=8388608 cargo test --workspace --all-targets --locked --no-fail-fast -- --test-threads=3` with bubblewrap 0.11.0. The final-revision rerun is in progress.
- Workspace Clippy passed with `-D warnings -A clippy::cloned_ref_to_slice_refs`. The exception covers an existing Core test assertion.
- `MARBLE_HOST_TESTS=1 swift build`, `MARBLE_HOST_TESTS=1 swift test`, and Swift app and widget source parsing.
- `MARBLE_BINARY=$PWD/target/debug/glass-marble ./apps/glass-marble-ios/scripts/test-live.sh` against a disposable fixture host. 241 tests, one skipped, zero failures.
- The concurrent-turn fixture ran Marble and Engineer together. Stopping Marble left Engineer running, and Stop everything queued a later turn until Resume.
- The build metadata check verified equivalent full commits for a merge with the same tree and a mismatch for a merge with a different tree.
- `python3 scripts/check-documentation-wiki.py --base 198e346`.
- Xcode 26.6 built the unsigned arm64 device Release with the iOS 26.5 SDK. The published archive matched the independently verified local archive byte for byte.

## iOS 26.5 Simulator

These captures use build 9 from `8b907b0837a45cab833112f0793057908a23c38a`, the revision embedded in the IPA. The broader design matrix is still running.

| Design check | Before | Build 9 |
| --- | --- | --- |
| Transcript and jump arrow | [Earlier arrow on a short reply](screenshots/design-before-59650dd/jump-after-short-reply-iphonese3-dark-ax1.png) | [iPhone SE dark AX1](screenshots/design-after-8b907b0/iphonese3-dark-ax1/jump-states.png) shows a short reply, the final line of a long reply, the arrow after scrolling up, and the final line after tapping Jump. |
| Transcript avatars with keyboard hidden | [Earlier chat avatars](screenshots/design-before-95d57d6/iphone14promax-light-chat-sheets.png) | [iPhone SE dark AX1](screenshots/design-after-8b907b0/iphonese3-dark-ax1/working-and-settled-avatar.png) shows Engineer working and settling. |
| Inline approval and steering | [Earlier approval card](screenshots/design-before-95d57d6/iphone17pro-light-approval.png) | [Three fresh iPhone 17 Pro runs](screenshots/design-after-8b907b0/iphone17pro-light/approval-before-first-swipe.png) show the fields, each approval action, and Add a follow-up above the keyboard before any swipe. |
