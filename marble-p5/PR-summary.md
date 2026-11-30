## Summary

- Everyone routes unaddressed requests to one or two relevant agents. Named mentions, handoffs, and Ask everyone allow explicit routing. Threads refresh on reconnect, and Stop cancels the selected responder.
- MarbleTheme sets the cream and warm dark surfaces for grouped rows, pushed views, and sheets. The glass composer uses the iOS 26 safe-area bar and soft scroll edge. Jump appears when the user has scrolled away from the end of an overflowing transcript.
- Tool and skill descriptions render inline Markdown. Settings uses readable form widths, native model checkmarks, and 44-point actions. Larger avatars make their shape and motion visible in transcripts.
- The compact host notice compares full commit IDs and recognizes a merge that preserves Marble's source. A dismissed notice stays hidden until the host revision changes. Paused notices clear navigation and tab controls and share a safe-area bar with the composer.
- Concurrent turns get individual Live Activities with an agent name, action, and elapsed time. Task-specific Stop is available in Marble, on the Lock Screen, and in the expanded Dynamic Island. The compact Island shows the active count.
- Scoped macOS chats rotate credentials through the host credential broker. Their shell sandbox limits reads to the current chat and workspace plus required system paths.
- **The OCI host needs redeployment after merge.**

## Simulator evidence

Build 11 has a known iPad light direct-chat issue. With the keyboard open, a long reply can settle with its final line behind the composer. The manifest links the reproduced failure and the expected position.

- [Build 11 Simulator manifest](https://github.com/wanazhar/glass/blob/pr-assets/marble-p5/MANIFEST-3a8c6fb.md) documents the reviewed captures, earlier baselines, and fixture setup.
- [Keyboard-open composer comparisons](https://github.com/wanazhar/glass/blob/pr-assets/marble-p5/MANIFEST-3a8c6fb.md#composer-with-the-keyboard-open) cover light and dark on iPhone 14 Pro Max and 13-inch iPad Pro.
- [Regression captures](https://github.com/wanazhar/glass/blob/pr-assets/marble-p5/MANIFEST-3a8c6fb.md#regression-captures) cover transcript scrolling and Jump, approval visibility, Pause, and concurrent Live Activities.

## Local validation

- The local Rust workspace passed with 5,744 tests, zero failures, and six ignored.
- Fixture-backed Swift suite completed with 241 tests, one TLS skip, and zero failures. App and Live Activity sources also passed Swift parsing.
- Workspace Clippy passed with `-D warnings -A clippy::cloned_ref_to_slice_refs`. The exception covers an existing Core test assertion.
- The local deployment merge test matched build 11 against main at 48ddcb4. It also accepted companion-app and review-asset changes and detected changes to Core, Marble's host and iOS app, the runtime client, and the lockfile.
- Formatting, whitespace, and documentation inventory checks passed.

## Unsigned Release IPA

[Download GlassMarble 0.2.0 (11)](https://raw.githubusercontent.com/wanazhar/glass/pr-assets/marble-p5/GlassMarble-3a8c6fb.ipa)

Commit `3a8c6fbc5d3112afcd2984333744cf8412847f4a`. The archive is 2,450,251 bytes and contains the unsigned arm64 iPhoneOS app and Live Activity extension. The app embeds the full commit.

SHA-256 `1e7572c4d268ab4cf04f03c40856418428095ce1d4bdfccbf59d900c27803e67`.
