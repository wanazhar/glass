# Marble P5 review update

Release revision `95d57d6b15f795e52f73966a50ca909ad6cb738b` includes the follow-up fixes on [PR #159](https://github.com/wanazhar/glass/pull/159). Earlier captures and results retain their original revisions in the [evidence index](README.md).

## Apple build and package

- Xcode 26.6 built the unsigned device Release on `95d57d6` and the iOS 26.5 Simulator test build on `9a28bbb`. Both revisions have identical Swift application and widget sources.
- [GlassMarble 0.2.0 (6)](https://raw.githubusercontent.com/wanazhar/glass/be3feefde74f17aafe406c132d97d4c1db7a9c06/marble-p5/GlassMarble-95d57d6.ipa) is 2,366,789 bytes. SHA-256 is `6c47afd83bd2eeb1488b955d45b8cb8f1df7bb58d87673ba0fb35314749eb9d1`.
- ZIP integrity, embedded revision, and executable permissions passed independent verification. The app and embedded WidgetKit extension are unsigned arm64 iPhoneOS binaries with matching version fields, and the app enables Live Activities.

## Local checks

- The locked Marble Rust suite passed with 377 tests and one ignored. The regression tests cover mention-only routing, a three-agent handoff from one initial selection, cancelling Lead while Engineer still completes, clean round interruption, formatted mentions, and email addresses in handoff text.
- Marble Clippy, Rust formatting, Swift source parsing, the Swift host build, and the documentation inventory check passed.
- The Swift host suite ran 241 tests with 12 skips and zero failures. The same suite against a disposable local fixture ran 241 tests with one skip and zero failures.

## Simulator evidence

- The iPhone 17 Pro retest used a proxy to disconnect the app’s event stream. The fixture host stayed running and created an empty Everyone thread without emitting an event. After reconnecting to the same host, the list showed the thread and no refresh alert appeared. [Screenshots](screenshots/retest-9a28bbb/iphone17pro-light-reconnect) · [Recording](recordings/everyone-reconnect-iphone17pro-light-9a28bbb.mp4)
- The two-responder Stop behavior was verified through the host’s task cancellation endpoint. The multi-responder case was not rerun from Dynamic Island.

[Original P5 verification and coverage notes](MANIFEST-06dcdf7.md)
