# Glass iOS round 9: connection, Threads drawer, streaming, type scale, delete, splash

## Summary

- **Connection (bug 1).** A healthy event stream now survives the scene going inactive (screen recording banner, Control Center, Live Activity updates). An interrupted or cancelled stream is retried with exponential backoff and jitter that resets after each successful connection. Root cause of the endless "Connecting to your host…": `URLSessionTransport.stream` forced every stream's timeout to 60 s, so a socket that went quiet (lost NAT mapping) hung for a minute. Each stream now keeps its own idle limit; `/api/events` uses 25 s because the host writes at least every 15 s.
- **Edge swipe (bug 1b).** The chat no longer scales or zooms on a leading-edge swipe. The swipe opens Threads.
- **Threads drawer (bug 2).** On iPhone, Threads is a leading-edge drawer. It slides in with the system spring, the chat shifts and dims, and you can drag it open from the edge. A tap or swipe outside closes it. There is no blur or cross-fade, Reduce Motion is respected, and iPad keeps a split-view sidebar.
- **Streaming (bug 3).** Incoming deltas are buffered and revealed on a per-frame timeline at a steady pace that eases toward the backlog and is capped, so a burst never lands all at once. Markdown blocks are parsed incrementally, and the reply follows the bottom only while you are at the bottom.
- **Type scale (bug 4).** One app-wide scale (`Design.title/headline/body/secondary/header/caption/mono`) on the Dynamic Type ramp replaces the ad-hoc fonts. `settingsStyle()` gives every settings sub-page, sheet and picker the main Settings page's row, header, footer, tint and background. Navigation titles use the same semibold treatment.
- **Model picker.** Each row shows a readable name, with the full id on a smaller line truncated in the middle.
- **Connection status.** "Connecting to your host…" takes the composer's place on its own surface, so it no longer overlaps the empty-state suggestions. Settings reads the open conversation's stream state, so it can't say "Connected" while the chat is connecting.
- **Delete (bug 5).** Swipe-to-delete removes the row immediately while the host deletes in the background. If the host refuses, the row returns to its place with a short error. Rapid deletes, including the open thread, leave no stale rows, duplicates or spinners.
- **Splash (bug 6).** A Metal ripple surface refracts the background and the orb. Touch and drag spawn ripples with light haptics, and the single orb moves by matched geometry into the empty state, with no doubled orb. Skip and tap-to-continue stay. Reduce Motion and Low Power Mode get a static orb with a fade.
- Build 21.

## Simulator evidence

| Change | Evidence |
| --- | --- |
| Bug 1, before (main) | [Recording](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug1-before-main.mp4?raw=true): each inactive/active flap reopens the stream and shows the Connecting row, which then hangs on a stalled socket |
| Bug 1, after | [Recording](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug1-after.mp4?raw=true): three flaps open no new streams and the chat stays Live. After a stalled socket it recovers and replies, and the Live Activity stays up |
| Bug 2 drawer | [Recording](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug2-drawer.mp4?raw=true) · [Frames](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug2-open-frames.png?raw=true) |
| Bug 3 bursty + stalled host | [Recording](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug3-bursty-stalls.mp4?raw=true) · [Frames, 0.5 s apart](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug3-pace-frames.png?raw=true) |
| Bug 4 every settings screen and the model picker | Before [Light](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug4-before-light.png?raw=true) · [Dark](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug4-before-dark.png?raw=true) / After [Light](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug4-after-light.png?raw=true) · [Dark](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug4-after-dark.png?raw=true) |
| Bug 5 back-to-back deletes | [Recording](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug5-delete.mp4?raw=true) · [Rollback with error](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug5-rollback-dark.png?raw=true) |
| Bug 6 splash | [Drag recording](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug6-splash-drag.mp4?raw=true) · Hand-off frames [Light](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug6-handoff-light-frames.png?raw=true) · [Dark](https://github.com/wanazhar/glass/blob/ios-round9/pr-assets/glass-ios-round9/bug6-handoff-dark-frames.png?raw=true) |

## Validation

Local only (Xcode 26.6, iPhone simulator, iOS 26.5):

- `swift test` in `apps/shared/GlassClientKit`: 118 tests passed.
- `GlassTests`, `GlassUITests/RoundThreeUITests` and `GlassUITests/PairingUITests` passed. New UI tests: `testThreadsDrawerSlidesFromTheLeadingEdge`, `testEveryScreenSharesTheSettingsTypeScale`, `testDeletingSeveralOlderThreadsRemovesEachAtOnce`, `testLaunchRipplesFollowADragThenHandOffToTheEmptyChat`.
- `scripts/e2e/run-e2e.sh` with `GLASS_E2E_ONLY=testInactiveSceneAndLiveActivityKeepTheConnection,testBurstyLongReplyRevealsSteadily` passed against the stand-in host. The harness's new `stalls` mode goes quiet for 3.5 s every nine deltas, then catches up.

## Unsigned build

Glass 0.1.1 (21), Release for arm64 iOS, built with `apps/glass-ios/scripts/package-unsigned-ipa.sh Round9`. It is on the `pr-assets` branch at `glass-ios-round9/Glass.ipa` and must be signed before it can be installed.
