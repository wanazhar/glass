## Summary

- Everyone routes unaddressed requests to one or two relevant agents. Named mentions, handoffs, and Ask everyone allow explicit routing. Threads refresh on reconnect, and Stop cancels the selected responder.
- MarbleTheme sets the cream and warm dark surfaces for grouped rows, pushed views, and sheets. The glass composer uses the iOS 26 safe-area bar and soft scroll edge. The transcript follows the final reply after layout settles. A drag into earlier text preserves the reading position when it also dismisses the keyboard.
- Tool and skill descriptions render inline Markdown. Settings uses readable form widths, native model checkmarks, and 44-point actions. Larger avatars make their shape and motion visible in transcripts.
- The compact host notice compares full commit IDs and recognizes a merge that preserves Marble's source. A dismissed notice stays hidden until the host revision changes. Paused notices clear navigation and tab controls and share a safe-area bar with the composer.
- Concurrent turns get individual Live Activities with an agent name, action, and elapsed time. Task-specific Stop is available in Marble, on the Lock Screen, and in the expanded Dynamic Island. The compact Island shows the active count.
- Scoped macOS chats rotate credentials through the host credential broker. Their shell sandbox limits reads to the current chat and workspace plus required system paths.
- **The OCI host needs redeployment after merge.**

## Simulator evidence

I reviewed all five light-mode iPad direct-chat captures from build 12. The final reply line was fully visible 49 points above the composer in every run, with the keyboard open and a draft typed.

- [Five iPad captures](https://github.com/wanazhar/glass/blob/pr-assets/marble-p5/MANIFEST-d555a85.md#light-ipad-direct-chat-with-the-keyboard-open)
- [iPhone SE review retest](https://github.com/wanazhar/glass/blob/pr-assets/marble-p5/MANIFEST-d555a85.md#history-drag-and-keyboard-dismissal) shows the older position held at 1 and 6 seconds after a drag dismissed the keyboard. The app responded to Jump and a subsequent deep drag. Jump can still appear after a shallow drag while the final line remains readable.
- [Build 11 evidence](https://github.com/wanazhar/glass/blob/pr-assets/marble-p5/MANIFEST-3a8c6fb.md) covers the broader palette, composer, approval, Pause, and Live Activity checks.
## Local validation

- Rust workspace build, formatting, and tests passed locally with 5,744 tests, zero failures, and six ignored.
- Workspace Clippy passed with the existing exception for a Core test assertion (`-D warnings -A clippy::cloned_ref_to_slice_refs`).
- Swift source parsing passed. The fixture-backed Swift suite completed with 241 tests, one TLS skip, and zero failures.
- Documentation inventory, whitespace, and deployment merge checks passed against main at `48ddcb4`.

## Unsigned Release IPA

[Download GlassMarble 0.2.0 (12)](https://raw.githubusercontent.com/wanazhar/glass/pr-assets/marble-p5/GlassMarble-d555a85.ipa)

Commit `d555a854d61d4c4a10e4935c288dbe99ec71f4df`. The 2,448,349-byte archive contains the unsigned arm64 iPhoneOS app and Live Activity extension. The app embeds the full commit.

SHA-256 `4e1bf00166d1a381e0246d54b32789ff74706f7946bfc76b861dd6e39093d4c0`.
