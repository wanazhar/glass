# Marble P5 design review

[PR #159](https://github.com/wanazhar/glass/pull/159) · [Evidence index](README.md)

## Unsigned Release IPA

[Historical build 9 IPA](https://github.com/wanazhar/glass/blob/2cf7a3cebe9b43030ca87791703073fba8b44e46/marble-p5/GlassMarble-8b907b0.ipa)

GlassMarble 0.2.0 (9), from `8b907b0837a45cab833112f0793057908a23c38a`.

| Size | SHA-256 |
| ---: | --- |
| 2,427,676 bytes | `bce8d6d3a4f47b2d67748f5483b3a50a6d9039dd2bcd4631020bc301c682f692` |

The ZIP contains unsigned, executable arm64 iPhoneOS app and WidgetKit binaries. The app is `com.wanazhar.glassmarble` with `NSSupportsLiveActivities=true`. The extension is `com.wanazhar.glassmarble.LiveActivity`. The app embeds the full release revision.

## Local validation

- `cargo fmt --all -- --check` and `git diff --check 198e346..HEAD`.
- `cargo test -p glass-marble --locked -- --test-threads=4` and `cargo clippy -p glass-marble --all-targets --all-features --locked -- -D warnings`.
- `RUST_MIN_STACK=8388608 cargo test --workspace --all-targets --locked --no-fail-fast -- --test-threads=3` with bubblewrap 0.11.0. 5,744 passed, zero failed, six ignored.
- Workspace Clippy passed with `-D warnings -A clippy::cloned_ref_to_slice_refs`. The exception covers an existing Core test assertion.
- `MARBLE_HOST_TESTS=1 swift build`, `MARBLE_HOST_TESTS=1 swift test`, and Swift app and widget source parsing.
- `MARBLE_BINARY=$PWD/target/debug/glass-marble ./apps/glass-marble-ios/scripts/test-live.sh` against a disposable fixture host. 241 tests, one skipped, zero failures.
- The concurrent-turn fixture ran Marble and Engineer together. Stopping Marble left Engineer running, and Stop everything queued a later turn until Resume.
- The build metadata check verified equivalent full commits for a merge with the same tree and a mismatch for a merge with a different tree.
- `python3 scripts/check-documentation-wiki.py --base 198e346`.
- Xcode 26.6 built the unsigned arm64 device Release with the iOS 26.5 SDK. The published archive matched the independently verified local archive byte for byte.

## iOS 26.5 Simulator

These captures use build 9 from `8b907b0837a45cab833112f0793057908a23c38a`, the revision embedded in the historical IPA. This revision intermittently stalled in the app after Stop Lead. The [evidence index](README.md) links to the latest revision.

| Design check | Before | Build 9 |
| --- | --- | --- |
| Transcript and jump arrow | [Earlier arrow on a short reply](screenshots/design-before-59650dd/jump-after-short-reply-iphonese3-dark-ax1.png) | [iPhone SE dark AX1](screenshots/design-after-8b907b0/iphonese3-dark-ax1/jump-states.png) shows a short reply, the final line of a long reply, the arrow after scrolling up, and the final line after tapping Jump. |
| Transcript avatars with keyboard hidden | [Earlier chat avatars](screenshots/design-before-95d57d6/iphone14promax-light-chat-sheets.png) | [iPhone SE dark AX1](screenshots/design-after-8b907b0/iphonese3-dark-ax1/working-and-settled-avatar.png) shows Engineer working and settling. |
| Inline approval and steering | [Earlier approval card](screenshots/design-before-95d57d6/iphone17pro-light-approval.png) | [Three fresh iPhone 17 Pro runs](screenshots/design-after-8b907b0/iphone17pro-light/approval-before-first-swipe.png) show the fields, each approval action, and Add a follow-up above the keyboard before any swipe. |
| Paused styling and banner clearance on iPad | [Earlier floating tab bar overlap](screenshots/design-before-59650dd/paused-settings-ipad-light.png) | [Settings, Everyone, and chat](screenshots/design-after-8b907b0/ipadpro13-light/paused-settings-everyone-chat.png) show the floating tabs, Settings footer, Everyone's pause icon, and chat composer. [Thread, Scheduled, and after Resume](screenshots/design-after-8b907b0/ipadpro13-light/paused-thread-scheduled-and-resume.png) show where the notice sits and that it clears after resuming. |
| Concurrent Live Activities | [Earlier compact Island](screenshots/design-after-6e98026/iphone14promax-light/island-compact-one-visible.png) | [iPhone 14 Pro Max before Stop](screenshots/design-after-8b907b0/iphone14promax-light/live-activities-before-stop.png) shows two active responders in the Island and two Lock Screen cards with Stop. [After Lock Screen Stop on Lead](screenshots/design-after-8b907b0/iphone14promax-light/live-activities-after-lock-screen-stop.png) shows Engineer continuing in both system surfaces and in the app. |
| Empty chat and Profile at SE AX1 | [Earlier empty chat](screenshots/design-before-95d57d6/se-dark-ax1-empty-chat.png) and [earlier Profile](screenshots/design-before-95d57d6/se-dark-ax1-profile-scroll.png) | [iPhone SE dark AX1](screenshots/design-after-8b907b0/iphonese3-dark-ax1/empty-chat-and-profile.png) shows the hint above the keyboard with an empty and filled draft, the draft retained after dismissing the keyboard, and Profile’s trailing values and soft top edge. |
| Stop one responder in Everyone | [Earlier targeted Stop](MANIFEST-6e98026.md#ios-265-simulator) | [iPhone 17 Pro before and after Stop Lead in the app](screenshots/design-after-8b907b0/iphone17pro-light/everyone-stop-lead.png) shows Engineer picking up the same request. [Island and Lock Screen Stop](screenshots/design-after-8b907b0/iphone17pro-light/island-and-lock-screen-stop.png) shows separate cancellation of the two running activities. |
