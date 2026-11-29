# Marble P5 design review

[PR #159](https://github.com/wanazhar/glass/pull/159) · [Evidence index](README.md)

## Unsigned Release IPA

[Historical build 9 IPA](https://github.com/wanazhar/glass/blob/ef72d9c72d84f618caca501343fd4c991c3a7d6e/marble-p5/GlassMarble-0afacf3.ipa)

GlassMarble 0.2.0 (9), from `0afacf336ff11a94a069af7380be9a1fa70e8bea`.

| Size | SHA-256 |
| ---: | --- |
| 2,423,300 bytes | `87efd4f9886dff792fc741f68c6d0f022d441b9f2353e54e8e34b7594f3bda4b` |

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
- Xcode 26.6 built the unsigned arm64 device Release with the iOS 26.5 SDK. The published archive matched the independently verified local archive byte for byte.

## iOS 26.5 Simulator

The build 9 captures are from `0afacf336ff11a94a069af7380be9a1fa70e8bea`, the source revision embedded in the IPA. The audit used iPhone 14 Pro Max, iPhone SE (3rd generation), iPhone 17 Pro, and 13-inch iPad Pro. The original screenshots and recordings are also available in the [evidence index](README.md).

| Review item | Before | Build 9 |
| --- | --- | --- |
| Inline Markdown and the tool description gap | [Build 6 tool descriptions](screenshots/design-before-95d57d6/ipad-light-tools.png) | [iPad inline code and corrected wording](screenshots/design-after-0afacf3/ipadpro13-light/tools-inline-markdown.png) |
| Transcript jump arrow | [Earlier arrow after a short reply](screenshots/design-before-59650dd/jump-after-short-reply-iphone14promax-light.png) | SE AX1 [short reply](screenshots/design-after-0afacf3/iphonese3-dark-ax1/short-no-jump.png), [long reply scrolled up](screenshots/design-after-0afacf3/iphonese3-dark-ax1/long-scrolled-up-jump.png), [after Jump](screenshots/design-after-0afacf3/iphonese3-dark-ax1/after-jump-hidden.png), and [long reply at the bottom](screenshots/design-after-0afacf3/iphonese3-dark-ax1/long-at-bottom-no-jump.png) |
| Paused state and banner placement | [Build 6 phone Settings and Everyone](screenshots/design-before-95d57d6/iphone14promax-light-settings-activity.png), [iPad tab overlap](screenshots/design-before-59650dd/paused-settings-ipad-light.png), and [build 8 chat without its composer](screenshots/design-before-536a89d/iphone14promax-light/paused-chat-covered-composer.png) | iPhone [Settings and footer](screenshots/design-after-0afacf3/iphone14promax-light/paused-settings-scrolled.png), [Everyone](screenshots/design-after-0afacf3/iphone14promax-light/paused-everyone.png), [keyboard](screenshots/design-after-0afacf3/iphone14promax-light/paused-chat-keyboard.png), [paused thread](screenshots/design-after-0afacf3/iphone14promax-light/paused-thread.png), [resumed thread](screenshots/design-after-0afacf3/iphone14promax-light/resumed-thread.png), and [Scheduled](screenshots/design-after-0afacf3/iphone14promax-light/paused-scheduled.png). iPad [Settings and floating tabs](screenshots/design-after-0afacf3/ipadpro13-light/paused-settings.png), [Everyone](screenshots/design-after-0afacf3/ipadpro13-light/paused-everyone.png), [chat](screenshots/design-after-0afacf3/ipadpro13-light/paused-chat.png), [thread](screenshots/design-after-0afacf3/ipadpro13-light/paused-thread.png), [resumed chat](screenshots/design-after-0afacf3/ipadpro13-light/resumed-chat.png), and [Scheduled](screenshots/design-after-0afacf3/ipadpro13-light/paused-scheduled.png). |
| Larger working and settled transcript avatars | [Build 6 chat captures](screenshots/design-before-95d57d6/iphone14promax-light-chat-sheets.png) | SE AX1 with the keyboard hidden, [working](screenshots/design-after-0afacf3/iphonese3-dark-ax1/avatar-working-keyboard-hidden.png) and [settled](screenshots/design-after-0afacf3/iphonese3-dark-ax1/avatar-settled-keyboard-hidden.png). |
| Live Activity phases, concurrency, and Stop | [Build 7 compact Island during overlap](screenshots/design-after-6e98026/iphone14promax-light/island-compact-one-visible.png) | [Compact Island with two active](screenshots/design-after-0afacf3/iphone14promax-live-activity/island-compact-two-active.png), [expanded Island naming both responders](screenshots/design-after-0afacf3/iphone14promax-live-activity/island-expanded-two-agents.png), [stacked Lock Screen activities](screenshots/design-after-0afacf3/iphone14promax-live-activity/lock-screen-two-stacked.png), and [two separate Lock Screen cards with Stop](screenshots/design-after-0afacf3/iphone14promax-live-activity/lock-screen-two-cards.png). Lock Screen Stop cancelled Lead’s turn alone, leaving Engineer on the [Lock Screen](screenshots/design-after-0afacf3/iphone14promax-live-activity/lock-screen-after-stop-lead.png), the [expanded Island](screenshots/design-after-0afacf3/iphone14promax-live-activity/island-expanded-after-stop-lead.png), and [in the app](screenshots/design-after-0afacf3/iphone14promax-live-activity/app-engineer-still-working.png). |
| Readable iPad Connection width | [Build 6 iPad Settings and Connection](screenshots/design-before-95d57d6/ipad-light-settings-pause.png) | [Centered Connection form](screenshots/design-after-0afacf3/ipadpro13-light/connection-readable-width.png). |
