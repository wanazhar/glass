# Marble P5 release verification

Release revision `06dcdf794f969fa5216e1a0452e02e07ac473d6a` is based on `198e346cc960afc2dc17d1f39f2db93a124d55de`.

## Apple build and package

- Xcode 26.6, iOS 26.5 SDK and Simulator runtime, iOS 26.0 deployment target.
- Simulator `build-for-testing` and device Release build passed at the release revision.
- The [historical GlassMarble 0.2.0 (6) package](https://github.com/wanazhar/glass/blob/821644f756c176e670edad0418adb894c0663c41/marble-p5/GlassMarble-06dcdf7.ipa) is 2,364,427 bytes. SHA-256 is `437384c4034c3e4206a9267279a42f31481741182ea3995fcbe115c4886fcf36`. The [evidence index](README.md#unsigned-release-ipa) links to the current package.
- The published IPA passed ZIP integrity and binary checks. The app and embedded WidgetKit extension are unsigned executable arm64 binaries for iPhoneOS with matching bundle version fields. The app bundle reports the release revision and enables Live Activities.

## Local checks

- Swift source parse passed for the app, widget, and tests.
- Swift host build and suite passed with 241 tests, 12 skipped, and zero failures. The suite paired with a disposable local fixture also passed with 241 tests, one skip for a dedicated TLS fixture, and zero failures.
- The locked Rust workspace suite finished with 5,740 passed and six ignored at `38c8ab0`, using bubblewrap 0.11.0, an 8 MiB Rust test-thread stack, and three test threads. The later workspace run at `ceaad1c` hit an intermittent `glass-dev` cockpit listener assertion. All 771 `glass-dev` library tests passed in a serial rerun at `06dcdf7`. The Rust sources are identical across these revisions.
- Rust formatting, Core and Marble package checks, and documentation inventory checks passed. Package Clippy passed with an exception for an existing Core test lint.
- The macOS Marble suite, scoped shell test, and credential rotation regression passed during the audit. [macOS results](MANIFEST-78828f9.md)

## Simulator evidence

The [evidence index](README.md) identifies the revision of each set. The audit ran on iPhone 14 Pro Max, iPhone SE (3rd generation), and 13-inch iPad Pro in light and dark using default, XXXL, and AX1 text. The fixtures run locally. The host mismatch notice is expected when the installed app and fixture host carry different revisions.

- [Connection, Profile, agent sheets and skill sharing at 32f5f3a](screenshots/retest-32f5f3a)
- [Connection title comparison](comparisons/connection-dark-ax1.png), [Profile title comparison](comparisons/profile-title-dark-ax1.png), and [Profile role wrapping comparison](comparisons/profile-role-dark-ax1.png)
- The `38c8ab0` build passed all four compact chat assertions on iPhone SE at dark AX1. The draft wrapped above the keyboard. Profile was also opened and scrolled. [Original screenshots](screenshots/retest-38c8ab0/iphonese3-dark-ax1-chat-profile) · [Keyboard comparison](comparisons/retest-se-dark-ax1-keyboard.png)
- At `38c8ab0`, New agent and Share skill passed on iPhone SE at light AX1 and on iPad at light and dark AX1. [Original screenshots](screenshots/retest-38c8ab0) · [New agent comparison](comparisons/retest-ipad-dark-ax1-new-agent.png)
- At `06dcdf7`, all seven nested Settings screens opened on iPhone 14 Pro Max at dark AX1, and the cleanup and Restore flow passed on iPhone 17 Pro in light mode. [Screenshots](screenshots/retest-06dcdf7) · [Settings recording](recordings/settings-iphone14promax-dark-ax1-06dcdf7.mp4) · [Cleanup and Restore recording](recordings/pruning-iphone17pro-light-06dcdf7.mp4)
- At `06dcdf7`, private-memory consent passed at light AX1 on iPhone 17 Pro, and inline approval passed in light mode at default size on iPhone 14 Pro Max. The local approval harness used the visible Marble row as its pairing readiness check. [Consent recording](recordings/consent-iphone17pro-light-ax1-06dcdf7.mp4) · [Approval recording](recordings/inline-approval-iphone14promax-light-06dcdf7.mp4)
