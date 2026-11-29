# Marble P5 design review

[PR #159](https://github.com/wanazhar/glass/pull/159) · [Evidence index](README.md)

## Unsigned Release IPA

[Historical build 7 IPA](https://github.com/wanazhar/glass/blob/7989e8638247234b46c5f854c8e1d1ca2dad38dc/marble-p5/GlassMarble-6e98026.ipa)

GlassMarble 0.2.0 (7), from `6e980263eb200aac5288c9a80ddffe4efa19d71a`.

| Size | SHA-256 |
| ---: | --- |
| 2,399,887 bytes | `5d2e9ed562ebbcb230a3e56faeda2a5e3f8577934c9dbd03bcd96d991b3bffc3` |

The ZIP contains unsigned, executable arm64 iPhoneOS app and WidgetKit binaries. The app is `com.wanazhar.glassmarble` with `NSSupportsLiveActivities=true`. The extension is `com.wanazhar.glassmarble.LiveActivity`. The app embeds the full release revision.

## Local validation

- `cargo fmt --all -- --check` and `git diff --check 198e346..HEAD`.
- `cargo test -p glass-marble --locked -- --test-threads=4` and `cargo clippy -p glass-marble --all-targets --all-features --locked -- -D warnings`.
- `RUST_MIN_STACK=8388608 cargo test --workspace --all-targets --locked --no-fail-fast -- --test-threads=3` with bubblewrap 0.11.0. 5,744 passed, six ignored.
- `MARBLE_HOST_TESTS=1 swift build`, `MARBLE_HOST_TESTS=1 swift test`, and Swift app and widget source parsing.
- `MARBLE_BINARY=$PWD/target/debug/glass-marble ./apps/glass-marble-ios/scripts/test-live.sh` against a disposable fixture host. 241 tests, one skipped, zero failures.
- The concurrent-turn fixture ran Marble and Engineer together. Stopping Marble left Engineer running, and Stop everything queued a later turn until Resume.
- The build metadata check verified equivalent full commits for a merge with the same tree and a mismatch for a merge with a different tree.
- `python3 scripts/check-documentation-wiki.py --base 198e346`.
- Workspace Clippy passed with `-D warnings -A clippy::cloned_ref_to_slice_refs`. The exception covers a test assertion already present in Core at the base revision.
- Xcode 26.6 built the unsigned arm64 device Release with the iOS 26.5 SDK. The published archive matched the independently verified local archive byte for byte.

## iOS 26.5 Simulator

The design-review captures below were recorded from the packaged source revision `6e980263`. Earlier layouts, later fixes, and the current release are linked with their original revisions in the [evidence index](README.md).

| Check | Before | Build 7 after |
| --- | --- | --- |
| Paused Settings and Everyone | [iPhone build 6 Settings and green Everyone indicator](screenshots/design-before-95d57d6/iphone14promax-light-settings-activity.png), [iPad floating tab bar crossing the notice](screenshots/design-before-59650dd/paused-settings-ipad-light.png) | [iPad comparison](comparisons/p5-design-ipad-paused.png), [iPad Everyone](screenshots/design-after-6e98026/ipad-light/paused-everyone.png), [iPad resumed](screenshots/design-after-6e98026/ipad-light/resumed.png), [iPhone Settings](screenshots/design-after-6e98026/iphone14promax-light/paused-settings.png), [iPhone Everyone](screenshots/design-after-6e98026/iphone14promax-light/paused-everyone.png) |
| Jump to latest | [iPhone 14 Pro Max light with short content](screenshots/design-before-59650dd/jump-after-short-reply-iphone14promax-light.png), [iPhone SE comparison](comparisons/p5-design-se-jump.png) | iPhone 14 Pro Max light [short](screenshots/design-after-6e98026/iphone14promax-light/short-no-jump.png), [scrolled up](screenshots/design-after-6e98026/iphone14promax-light/long-scrolled-up.png), [after tapping Jump](screenshots/design-after-6e98026/iphone14promax-light/long-after-jump.png). iPhone SE dark AX1 [short](screenshots/design-after-6e98026/iphonese3-dark-ax1/short-no-jump.png), [scrolled up](screenshots/design-after-6e98026/iphonese3-dark-ax1/long-scrolled-up.png), [after tapping Jump](screenshots/design-after-6e98026/iphonese3-dark-ax1/long-after-jump.png). |
| Avatar with the keyboard hidden | [Earlier P5 avatar recordings](README.md#p5-feature-and-behavior-captures) | iPhone 14 Pro Max [working](screenshots/design-after-6e98026/iphone14promax-light/working-avatar-keyboard-hidden.png) and [settled](screenshots/design-after-6e98026/iphone14promax-light/settled-avatar-keyboard-hidden.png). iPhone SE dark AX1 [working](screenshots/design-after-6e98026/iphonese3-dark-ax1/working-avatar-keyboard-hidden.png) and [settled](screenshots/design-after-6e98026/iphonese3-dark-ax1/settled-avatar-keyboard-hidden.png). |
| Stop one Everyone responder in the app |  | iPhone 14 Pro Max light [Stop Lead](screenshots/design-after-6e98026/iphone14promax-light/everyone-stop-lead.png) and [Engineer working afterward](screenshots/design-after-6e98026/iphone14promax-light/everyone-engineer-after-stop.png). The fixture recorded Lead as cancelled and Engineer as completed. |
| Live Activity Stop |  | iPhone 14 Pro Max [expanded Island with Engineer using a tool](screenshots/design-after-6e98026/iphone14promax-light/island-expanded-tool.png), [Island after Stop](screenshots/design-after-6e98026/iphone14promax-light/island-after-stop.png), [Lock Screen with Marble thinking](screenshots/design-after-6e98026/iphone14promax-light/lock-screen-stop.png), and [Lock Screen after Stop](screenshots/design-after-6e98026/iphone14promax-light/lock-screen-after-stop.png). |
| Concurrent work in the Island |  | [Marble working directly](screenshots/design-after-6e98026/iphone14promax-light/direct-turn-working.png) while [the compact Island shows Engineer](screenshots/design-after-6e98026/iphone14promax-light/island-compact-one-visible.png). Build 7 shows one agent’s status in the Island during overlap. |

The [iPhone 14 Pro Max recording](recordings/avatar-iphone14promax-light-keyboard-hidden-6e98026.mp4) shows Engineer’s avatar while working, streaming and settling with the keyboard hidden.
