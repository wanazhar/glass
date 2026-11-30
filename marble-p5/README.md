# Marble iOS P5 Simulator evidence

The audit used iOS 26.5 Simulator, Xcode 26.6, and an offline fixture host. Default, XXXL and AX1 are the Simulator’s `large`, `extra-extra-extra-large`, and `accessibility-medium` text sizes.

## Build 12

The [build 12 manifest](MANIFEST-d555a85.md) links five light-mode iPad runs with the keyboard open and the final reply line fully visible above the composer, plus the iPhone SE history-drag retest.

[Download the unsigned GlassMarble 0.2.0 (12) Release IPA](GlassMarble-d555a85.ipa). It embeds the source commit `d555a854d61d4c4a10e4935c288dbe99ec71f4df`.

| Size | SHA-256 |
| ---: | --- |
| 2,448,349 bytes | `4e1bf00166d1a381e0246d54b32789ff74706f7946bfc76b861dd6e39093d4c0` |

## Build 11

The [build 11 manifest](MANIFEST-3a8c6fb.md) links the Simulator captures, before-and-after comparisons, and validation. The captures and unsigned IPA use the same source commit.

With the keyboard open in iPad light direct chat, a long reply can settle with its final line behind the composer. The manifest includes the reproduction.

### Unsigned Release IPA

[Download GlassMarble 0.2.0 (11)](GlassMarble-3a8c6fb.ipa)

Build 11 uses `3a8c6fbc5d3112afcd2984333744cf8412847f4a`.

| Size | SHA-256 |
| ---: | --- |
| 2,450,251 bytes | `1e7572c4d268ab4cf04f03c40856418428095ce1d4bdfccbf59d900c27803e67` |

The archive contains the unsigned arm64 iPhoneOS app (`com.wanazhar.glassmarble`) and its WidgetKit extension (`com.wanazhar.glassmarble.LiveActivity`). The app embeds the full revision above.

The [build 6 baseline](screenshots/design-before-95d57d6), [build 7 captures](MANIFEST-6e98026.md), and build 9 retests at [`0afacf3`](MANIFEST-0afacf3.md), [`8b907b0`](MANIFEST-8b907b0.md), and [`8cf83df`](MANIFEST-8cf83df.md) record earlier stages of the review.

## Historical layout and typography audit

The item 17 and 18 baseline is [c12b589](https://github.com/wanazhar/glass/commit/c12b589eab53d19d40ca93b82e4bcde2a8ba98d3). The first audit revision is [78828f9](https://github.com/wanazhar/glass/commit/78828f9965e1adb7d668791b7a4c007ced9885a3). The [first-pass manifest](MANIFEST-78828f9.md) records the Simulator versions, captured screens, validation and findings from that revision.

| Simulator | Before, light | Before, dark | After layout and typography, light | After layout and typography, dark |
| --- | --- | --- | --- | --- |
| iPhone 14 Pro Max | [Default](screenshots/before-c12b589/iphone14promax-light-default), [XXXL](screenshots/before-c12b589/iphone14promax-light-xxxl), [AX1](screenshots/before-c12b589/iphone14promax-light-ax1) | [Default](screenshots/before-c12b589/iphone14promax-dark-default), [XXXL](screenshots/before-c12b589/iphone14promax-dark-xxxl), [AX1](screenshots/before-c12b589/iphone14promax-dark-ax1) | [Default](screenshots/after-78828f9/iphone14promax-light-default), [XXXL](screenshots/after-78828f9/iphone14promax-light-xxxl), [AX1](screenshots/after-78828f9/iphone14promax-light-ax1) | [Default](screenshots/after-78828f9/iphone14promax-dark-default), [XXXL](screenshots/after-78828f9/iphone14promax-dark-xxxl), [AX1](screenshots/after-78828f9/iphone14promax-dark-ax1) |
| iPhone SE (3rd generation) | [Default](screenshots/before-c12b589/iphonese3-light-default), [XXXL](screenshots/before-c12b589/iphonese3-light-xxxl), [AX1](screenshots/before-c12b589/iphonese3-light-ax1) | [Default](screenshots/before-c12b589/iphonese3-dark-default), [XXXL](screenshots/before-c12b589/iphonese3-dark-xxxl), [AX1](screenshots/before-c12b589/iphonese3-dark-ax1) | [Default](screenshots/after-78828f9/iphonese3-light-default), [XXXL](screenshots/after-78828f9/iphonese3-light-xxxl), [AX1](screenshots/after-78828f9/iphonese3-light-ax1) | [Default](screenshots/after-78828f9/iphonese3-dark-default), [XXXL](screenshots/after-78828f9/iphonese3-dark-xxxl), [AX1](screenshots/after-78828f9/iphonese3-dark-ax1) |
| 13-inch iPad Pro | [Default](screenshots/before-c12b589/ipadpro13-light-default), [XXXL](screenshots/before-c12b589/ipadpro13-light-xxxl), [AX1](screenshots/before-c12b589/ipadpro13-light-ax1) | [Default](screenshots/before-c12b589/ipadpro13-dark-default), [XXXL](screenshots/before-c12b589/ipadpro13-dark-xxxl), [AX1](screenshots/before-c12b589/ipadpro13-dark-ax1) | [Default](screenshots/after-78828f9/ipadpro13-light-default), [XXXL](screenshots/after-78828f9/ipadpro13-light-xxxl), [AX1](screenshots/after-78828f9/ipadpro13-light-ax1) | [Default](screenshots/after-78828f9/ipadpro13-dark-default), [XXXL](screenshots/after-78828f9/ipadpro13-dark-xxxl), [AX1](screenshots/after-78828f9/ipadpro13-dark-ax1) |

### Layout retest

The first-audit fixes were retested at `63afc126`. The broad captures include the roster, agent detail, chat, Everyone, Activity, onboarding, pairing, and the first-level Settings destinations.

| Simulator | Light | Dark |
| --- | --- | --- |
| iPhone 14 Pro Max | [Default](screenshots/retest-63afc126/a63-14pm-light-default) | [Default](screenshots/retest-63afc126/a63-14pm-dark-default), [AX1](screenshots/retest-63afc126/a63-14pm-dark-ax1) |
| iPhone SE (3rd generation) | [Default](screenshots/retest-63afc126/a63-se3-light-default), [AX1](screenshots/retest-63afc126/a63-se3-light-ax1), [Settings tail](screenshots/retest-63afc126/a63-se3-light-tail) | [Settings tail](screenshots/retest-63afc126/a63-se3-dark-tail) |
| 13-inch iPad Pro | [Default](screenshots/retest-63afc126/a63-ipad-light-default), [XXXL](screenshots/retest-63afc126/a63-ipad-light-xxxl) | [Default](screenshots/retest-63afc126/a63-ipad-dark-default) |

The before-and-after comparisons show the pairing background, Private chat contrast, Stop confirmation, and iPad Connection view with the host-build notice. [Light](comparisons/final-layout-light.png) · [Dark](comparisons/final-layout-dark.png)

[iPhone SE chat title](comparisons/audit-se-chat-header.png), [AX1 composer](comparisons/audit-ax1-chat-composer.png), [agent detail](comparisons/audit-se-agent-detail.png), [Everyone thread](comparisons/audit-everyone-thread.png), [Settings labels](comparisons/audit-settings-label-wrap.png), [Connection toggle](comparisons/audit-connection-toggle.png), and [Activity spacing](comparisons/audit-activity-spacing.png) show the first audit fixes.

Connection and Profile were retested at `32f5f3a`. The iPhone 14 Pro Max comparisons show the [Connection title](comparisons/connection-dark-ax1.png), [Profile title](comparisons/profile-title-dark-ax1.png), and [wrapped Profile role](comparisons/profile-role-dark-ax1.png) at AX1 in dark mode.

| Simulator | Light retest | Dark retest |
| --- | --- | --- |
| iPhone 14 Pro Max | [Connection and Profile, default](screenshots/retest-32f5f3a/iphone14promax-light-default-settings), [New agent and Share skill, default](screenshots/retest-32f5f3a/iphone14promax-light-default-sheets) | [Connection and Profile, AX1](screenshots/retest-32f5f3a/iphone14promax-dark-ax1-settings) |
| iPhone SE (3rd generation) | [New agent and Share skill, AX1](screenshots/retest-32f5f3a/iphonese3-light-ax1-sheets) | [Profile and pre-fix chat keyboard, AX1](screenshots/retest-32f5f3a/iphonese3-dark-ax1-chat-profile) |
| 13-inch iPad Pro | [Connection and Profile, default](screenshots/retest-32f5f3a/ipad-light-default-settings), [New agent and Share skill, AX1](screenshots/retest-32f5f3a/ipad-light-ax1-sheets) | [Connection and Profile, AX1](screenshots/retest-32f5f3a/ipad-dark-ax1), [New agent and Share skill, AX1](screenshots/retest-32f5f3a/ipad-dark-ax1-sheets) |

### Layout retest at `38c8ab0`

At `38c8ab0`, the [iPhone SE keyboard comparison](comparisons/retest-se-dark-ax1-keyboard.png) shows the draft clear of the empty-state hint, and the [iPad New agent comparison](comparisons/retest-ipad-dark-ax1-new-agent.png) shows the solid title bar above the scrolled form.

| Simulator | Light AX1 | Dark AX1 |
| --- | --- | --- |
| iPhone 14 Pro Max | | [Connection and Profile](screenshots/retest-38c8ab0/iphone14promax-dark-ax1-settings), [scrolling recording](recordings/settings-iphone14promax-dark-ax1-38c8ab0.mp4) |
| iPhone SE (3rd generation) | [New agent and Share skill](screenshots/retest-38c8ab0/iphonese3-light-ax1-sheets) | [Chat, keyboard and Profile](screenshots/retest-38c8ab0/iphonese3-dark-ax1-chat-profile), [Threads](screenshots/retest-38c8ab0/iphonese3-dark-ax1-threads) |
| 13-inch iPad Pro | [New agent and Share skill](screenshots/retest-38c8ab0/ipad-light-ax1-sheets) | [New agent and Share skill](screenshots/retest-38c8ab0/ipad-dark-ax1-sheets) |

The `06dcdf7` iPhone 14 Pro Max dark AX1 retest covers Model, Permissions, Memory & Skills, What Marble can use, About this host, Change host, and Add schedule. The [before-and-after comparison](comparisons/nested-settings-dark-ax1-06dcdf7.png) shows the opaque titles and the full Memory prompt. [Screenshots](screenshots/retest-06dcdf7/iphone14promax-dark-ax1-nested) · [Recording](recordings/settings-iphone14promax-dark-ax1-06dcdf7.mp4)

## Typography comparisons

| Screen | Light | Dark |
| --- | --- | --- |
| Agents | [Before and after](comparisons/typography-light-agents.png) | [Before and after](comparisons/typography-dark-agents.png) |
| Chat | [Before and after](comparisons/typography-light-chat-reply.png) | [Before and after](comparisons/typography-dark-chat-reply.png) |
| Everyone | [Before and after](comparisons/typography-light-everyone.png) | [Before and after](comparisons/typography-dark-everyone.png) |
| Settings | [Before and retest](comparisons/typography-final-light-settings.png) | [Before and retest](comparisons/typography-final-dark-settings.png) |

## P5 feature and behavior captures

- [Code, composer, and routing](comparisons/p5-feature-review-1.png) shows the horizontal scroll affordance, Copy, the open keyboard and routing to Engineer in light and dark.
- [Everyone and pause](comparisons/p5-feature-review-2.png) shows explicit Ask everyone and the persistent Paused notice in both appearances. The comparison records the confirmation before it moved to a centered alert.
- [New chat and tools](comparisons/p5-feature-review-3.png) shows the warm New chat background and failure text in light and dark.
- [iPhone and iPad in light and dark](screenshots/p5-c12b589) and [iPhone 17 Pro in light and dark](screenshots/p5-78828f9) contain the individual P5 captures.
- Private-memory consent at `231fbba` shows the request, memory picker, and reply after consent on the iPhone 17 Pro in light mode at AX1. [Original screenshots](screenshots/consent-231fbba/iphone17pro-light-ax1) · [Recording](recordings/consent-iphone17pro-light-ax1-231fbba.mp4)
- [Lock Screen and Dynamic Island](screenshots/live-activity) includes phase, elapsed time, a compact presentation, expanded Stop and Stopping, and the stale Lock Screen. The recordings show [phase changes and completion](recordings/live-activity-run2-finish.mp4) and [Stop and dismissal](recordings/live-activity-run3-exp-stop.mp4).
- The `38c8ab0` iPhone 14 Pro Max dark retest shows Engineer in the compact and expanded Dynamic Island, with Stop visible during the tool phase. [Screenshots](screenshots/retest-38c8ab0/iphone14promax-dark-live-activity) · [Recording](recordings/live-activity-iphone14promax-dark-38c8ab0.mp4)
- The `32f5f3a` avatar retest shows the roster, Everyone, and direct chat through idle, active, and settled states. [Light recording](recordings/avatar-iphone17pro-light-32f5f3a.mp4) · [Dark recording](recordings/avatar-iphone17pro-dark-32f5f3a.mp4)
- At `ceaad1c`, the visible transcript avatars rotate and pulse during a turn, then settle. The same avatars stay upright and static with Reduce Motion enabled. [Dark recording](recordings/avatar-iphone17pro-dark-ceaad1c.mp4) · [Light Reduce Motion recording](recordings/avatar-iphone17pro-light-reduce-ceaad1c.mp4) · [Direct chat frames](comparisons/ceaad-dark-transcript-working-keyboard-106-116s.png) · [Everyone frames](comparisons/ceaad-dark-everyone-working-36-46s.png) · [Reduce Motion frames](comparisons/ceaad-reduce-light-transcript-working-113-123s.png) · [Screenshots](screenshots/retest-ceaad1c)
- The iPhone 17 Pro avatar recordings at `63afc126` show the roster and chat header in [light](recordings/a63-17pro-light-avatar.mp4), Everyone and direct chat in [dark](recordings/a63-17pro-dark-avatar.mp4), and [Reduce Motion enabled](recordings/a63-17pro-light-reduce.mp4). The frame sequences show [idle breathing](comparisons/a63-light-idle-crops.png), [a larger rotation and pulse while working](comparisons/a63-light-working-crops.png), and a static avatar with Reduce Motion [at rest](comparisons/a63-reduce-idle-crops.png) and [while working](comparisons/a63-reduce-working-crops.png).
- The P5 app flow was recorded in [light](recordings/final-iphone17pro-light-main.mp4) and [dark](recordings/final-iphone17pro-dark-main.mp4). The [host version mismatch recording](recordings/final-iphone17pro-light-mm.mp4) uses the disposable fixture.
- The `06dcdf7` light iPhone 17 Pro run shows the memory source sheet, skill saving, selection and deselection in the cleanup card, Delete selected, and Restore. The run skipped editing the remembered text. [Screenshots](screenshots/retest-06dcdf7/iphone17pro-light-knowledge) · [Recording](recordings/pruning-iphone17pro-light-06dcdf7.mp4)
- The `06dcdf7` private-memory consent rerun on iPhone 17 Pro at light AX1 shows both requests, the picker, and the resulting replies. [Screenshots](screenshots/retest-06dcdf7/iphone17pro-light-ax1-consent) · [Recording](recordings/consent-iphone17pro-light-ax1-06dcdf7.mp4)
- The `06dcdf7` inline approval rerun on iPhone 14 Pro Max in light mode shows all three actions above the keyboard. [Screenshot](screenshots/retest-06dcdf7/iphone14promax-light-approval/p4-inline-approval.png) · [Recording](recordings/inline-approval-iphone14promax-light-06dcdf7.mp4)

## Everyone reconnect retest

On iPhone 17 Pro in light mode at the default text size, an empty thread created on the same host while the app’s event stream was disconnected appeared after reconnecting, with no refresh alert. This historical test ran on `9a28bbb`. [Screenshots](screenshots/retest-9a28bbb/iphone17pro-light-reconnect) · [Recording](recordings/everyone-reconnect-iphone17pro-light-9a28bbb.mp4)
