# Marble P5 build 11

[PR #159](https://github.com/wanazhar/glass/pull/159) · [Evidence index](README.md) · [Unsigned Release IPA](GlassMarble-3a8c6fb.ipa)

The IPA, Simulator app, and fixture host use source commit `3a8c6fbc5d3112afcd2984333744cf8412847f4a`. The IPA is version 0.2.0 (11), built for a generic iOS device in Release with Xcode 26.6 and the iOS 26.5 SDK. The archive contains the unsigned arm64 app and Live Activity extension and embeds the full commit in the app.

| Size | SHA-256 |
| ---: | --- |
| 2,450,251 bytes | `1e7572c4d268ab4cf04f03c40856418428095ce1d4bdfccbf59d900c27803e67` |

Simulator captures use the Debug test build of the same app source on iOS 26.5 (23F73) and an offline fixture host. Test-only changes add capture and navigation steps. Local fixtures supply replies, approvals, memories, skills, and concurrent turns. The notice lifecycle test temporarily swaps in an earlier host revision to trigger a mismatch.

[Build and fixture provenance](PROVENANCE-3a8c6fb.txt) · [Build 11 screenshots](screenshots/design-after-3a8c6fb) · [Build 11 recordings](recordings/design-after-3a8c6fb)

## Composer with the keyboard open

The direct-chat captures show the warm glass capsule, tinted caret, and enabled Send button. Scrolled frames show the transcript fading beneath the composer. The earlier builds in the comparison column were captured before the final palette and composer fixes.

| Simulator | Appearance | Before | Build 11 |
| --- | --- | --- | --- |
| iPhone 14 Pro Max | Light | [Build 9](screenshots/design-before-8cf83df/iphone14promax-light/composer) | [Direct chat and thread](screenshots/design-after-3a8c6fb/iphone14promax-light/composer) · [Recording](recordings/design-after-3a8c6fb/iphone14promax-light-composer.mp4) |
| iPhone 14 Pro Max | Dark | [Build 9](screenshots/design-before-8cf83df/iphone14promax-dark/composer) | [Direct chat and thread](screenshots/design-after-3a8c6fb/iphone14promax-dark/composer) · [Recording](recordings/design-after-3a8c6fb/iphone14promax-dark-composer.mp4) |
| 13-inch iPad Pro | Light | [Build 9](screenshots/design-before-8cf83df/ipadpro13-light/composer) | [Direct chat and thread](screenshots/design-after-3a8c6fb/ipadpro13-light/composer) |
| 13-inch iPad Pro | Dark | [Build 9](screenshots/design-before-8cf83df/ipadpro13-dark/composer) | [Direct chat and thread](screenshots/design-after-3a8c6fb/ipadpro13-dark/composer) |

The composer captures use a 40-line reply and show how the transcript fades beneath the glass after scrolling. On iPad light, the final reply line can still settle behind the composer in direct chat while the keyboard remains open. Two fresh runs on this revision captured [the clipped line](screenshots/design-after-3a8c6fb/ipadpro13-light/direct-retest/clipped.png) and [the expected bottom position](screenshots/design-after-3a8c6fb/ipadpro13-light/direct-retest/visible.png). A separate geometry trace recorded the correction landing 70 points short. Build 11 retains this issue.

## Palette and layout comparisons

- The empty Everyone card previously inherited a white list fill on [iPhone](screenshots/design-before-b8f927f/14pm-light-main/p5-everyone-paused.png) and [iPad](screenshots/design-before-b8f927f/ipad13-light-main/p5-everyone-paused.png). Build 11 uses the warm row palette on [iPhone light](screenshots/design-after-3a8c6fb/iphone14promax-light/palette-focus), [iPhone dark](screenshots/design-after-3a8c6fb/iphone14promax-dark/palette-focus), [iPad light](screenshots/design-after-3a8c6fb/ipadpro13-light/palette-focus), and [iPad dark](screenshots/design-after-3a8c6fb/ipadpro13-dark/palette-focus).
- The iPad Agents split view previously painted a system-colored strip along the top. The [before captures](screenshots/design-before-e7f6615/ipadpro13) and [light](screenshots/design-after-3a8c6fb/ipadpro13-light/split-view) and [dark](screenshots/design-after-3a8c6fb/ipadpro13-dark/split-view) Build 11 captures show the corrected background and soft transcript edge on the Agents screen and in pushed chats.

| Screen group | iPhone light | iPhone dark | iPad light | iPad dark |
| --- | --- | --- | --- | --- |
| Conversations, New chat, Tool detail, and Everyone | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/main) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/main) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/main) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/main) |
| About this host, Change host, Add schedule, Model, Permissions, and What Marble can use | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/nested) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/nested) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/nested) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/nested) |
| Memory and Skills, Recently Deleted, and cleanup | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/knowledge) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/knowledge) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/knowledge) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/knowledge) |
| Private memory consent and choice of memory | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/consent) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/consent) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/consent) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/consent) |
| Pairing, Agents, Profile, New agent, Activity, Settings and chat menus | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/layout-audit) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/layout-audit) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/layout-audit) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/layout-audit) |
| Saved and learned skill detail and sharing | [iPhone light](screenshots/design-after-3a8c6fb/iphone14promax-light/learned-skill) | [iPhone dark](screenshots/design-after-3a8c6fb/iphone14promax-dark/learned-skill) | [iPad light](screenshots/design-after-3a8c6fb/ipadpro13-light/learned-skill) | [iPad dark](screenshots/design-after-3a8c6fb/ipadpro13-dark/learned-skill) |
| Everyone archive and Import Agent | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/everyone-archive-and-import) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/everyone-archive-and-import) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/everyone-archive-and-import) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/everyone-archive-and-import) |
| Private archive and Recently Deleted | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/private-archive) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/private-archive) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/private-archive) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/private-archive) |
| Agent profile, allowed tools, and Duplicate agent | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/agent-management) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/agent-management) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/agent-management) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/agent-management) |
| Activity memory-suggestion review | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/memory-suggestion) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/memory-suggestion) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/memory-suggestion) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/memory-suggestion) |
| Edit an existing schedule | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/schedule-edit) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/schedule-edit) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/schedule-edit) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/schedule-edit) |
| Conversations search, chat Find, and thread search | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/search) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/search) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/search) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/search) |
| Group chat, crew presets, and Thread info | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-light/group-thread) | [Captures](screenshots/design-after-3a8c6fb/iphone14promax-dark/group-thread) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-light/group-thread) | [Captures](screenshots/design-after-3a8c6fb/ipadpro13-dark/group-thread) |

The Conversations search fixture shows the empty results state. Direct chat Find and group-thread search show populated matches.

| Screen or flow | Before | Build 11 |
| --- | --- | --- |
| Conversations, New chat, Tool detail, and Everyone routing | [iPhone chat and sheets](screenshots/design-before-95d57d6/iphone14promax-light-chat-sheets.png) | [iPhone light](screenshots/design-after-3a8c6fb/iphone14promax-light/main) · [iPhone dark](screenshots/design-after-3a8c6fb/iphone14promax-dark/main) · [iPad light](screenshots/design-after-3a8c6fb/ipadpro13-light/main) · [iPad dark](screenshots/design-after-3a8c6fb/ipadpro13-dark/main) |
| Inline code and description spacing in What Marble can use | [iPad light](screenshots/design-before-95d57d6/ipad-light-tools.png) | [At rest](screenshots/design-after-3a8c6fb/ipadpro13-light/nested/audit-nested-what-marble-can-use.png) · [Soft edge on scroll](screenshots/design-after-3a8c6fb/ipadpro13-light/nested/audit-nested-what-marble-can-use-scrolled1.png) |
| Settings row sizes, Model selection, and Recent decisions spacing | [iPhone 14 Pro Max light](screenshots/design-before-95d57d6/iphone14promax-light-settings-activity.png) | [Settings](screenshots/design-after-3a8c6fb/iphone14promax-light/layout-audit/audit-settings.png) · [Model](screenshots/design-after-3a8c6fb/iphone14promax-light/nested/audit-nested-model.png) · [Activity in Settings](screenshots/design-after-3a8c6fb/iphone14promax-light/layout-audit/audit-settings-activity.png) |
| Short reply with room to spare | [SE dark AX1 with Jump visible](screenshots/design-before-59650dd/jump-after-short-reply-iphonese3-dark-ax1.png) | [SE dark AX1 with Jump hidden](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/jump-and-avatar) |
| Settings footer and paused notice | [iPhone footer](screenshots/design-before-536a89d/iphone14promax-light/paused-settings-covered-footer.png) · [iPad tab bar overlap](screenshots/design-before-59650dd/paused-settings-ipad-light.png) | [iPhone Settings and Scheduled](screenshots/design-after-3a8c6fb/iphone14promax-light/paused) · [iPad Settings at rest](screenshots/design-after-3a8c6fb/ipadpro13-light/paused/audit-p6-04-settings-paused.png) · [iPad Settings scrolled](screenshots/design-after-3a8c6fb/ipadpro13-light/paused/audit-p6-04-settings-paused-scrolled-low-banner.png) |
| Host build mismatch | [iPhone 17 Pro notice above the title](screenshots/design-before-95d57d6/iphone17pro-light-host-mismatch.png) | [Notice lifecycle](screenshots/design-after-3a8c6fb/iphone17pro-light/host-notice) |
| First approval parameters and steering field | [iPhone 17 Pro](screenshots/design-before-95d57d6/iphone17pro-light-approval.png) | [First approval before any scroll](screenshots/design-after-3a8c6fb/iphone17pro-light/first-approval/p4-approval-after-send.png) |
| AX1 empty state under keyboard and Profile scroll edge | [Empty chat](screenshots/design-before-95d57d6/se-dark-ax1-empty-chat.png) · [Profile](screenshots/design-before-95d57d6/se-dark-ax1-profile-scroll.png) | [Empty chat and Profile controls](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/small-screen) |

## Regression captures

| Behavior | Simulator captures |
| --- | --- |
| Short and long replies, end visibility, and Jump | [SE dark AX1 short and long](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/jump-and-avatar) · [SE dark AX1 keyboard follow](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/keyboard-follow) · [SE keyboard dismissal](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/jump-stability) · [iPad light](screenshots/design-after-3a8c6fb/ipadpro13-light/keyboard-follow) · [iPad dark](screenshots/design-after-3a8c6fb/ipadpro13-dark/keyboard-follow) |
| iPhone SE AX1 empty hint and Profile controls | [Empty chat, draft, and scrolled Profile](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/small-screen) |
| First private-chat approval before any scroll | [iPhone 17 Pro light](screenshots/design-after-3a8c6fb/iphone17pro-light/first-approval/p4-approval-after-send.png) · [iPhone 17 Pro dark](screenshots/design-after-3a8c6fb/iphone17pro-dark/first-approval/p4-approval-after-send.png) |
| Host notice show, dismiss, relaunch, new mismatch, and matching host | [iPhone 17 Pro light](screenshots/design-after-3a8c6fb/iphone17pro-light/host-notice) · [iPhone 17 Pro dark](screenshots/design-after-3a8c6fb/iphone17pro-dark/host-notice) |
| Paused notice, Settings, toolbar, composer, keyboard, and Scheduled | [iPhone 14 Pro Max light](screenshots/design-after-3a8c6fb/iphone14promax-light/paused) · [iPad Settings and Everyone](screenshots/design-after-3a8c6fb/ipadpro13-light/paused) · [iPhone recording](recordings/design-after-3a8c6fb/iphone14promax-light-paused.mp4) |
| Working avatar with keyboard hidden | [iPhone SE dark AX1](screenshots/design-after-3a8c6fb/iphonese3-dark-ax1/jump-and-avatar/audit-p6-10-avatar-working-keyboard-hidden.png) · [Recording](recordings/design-after-3a8c6fb/iphonese3-dark-ax1-jump-and-avatar.mp4) |
| Two Lock Screen activities and Stop Lead | [Separate Stop buttons](screenshots/design-after-3a8c6fb/iphone14promax-light/lock-screen/audit-p6-20-lock-two-cards-granted.png) · [Engineer continues](screenshots/design-after-3a8c6fb/iphone14promax-light/lock-screen/audit-p6-20-lock-after-stop-one.png) · [Recording](recordings/design-after-3a8c6fb/iphone14promax-light-lock-screen.mp4) |
| Task-specific Stop in the app | [Stop Engineer in a separate chat](screenshots/design-after-3a8c6fb/iphone14promax-light/in-app-stop) · [Stop Lead in the Everyone thread](screenshots/design-after-3a8c6fb/iphone17pro-light/stop-lead/audit-p6-18-everyone-after-Stop-Lead.png) |
| Dynamic Island phases and two active responders | [Think, use a tool, and Stop](screenshots/design-after-3a8c6fb/iphone17pro-light/live-activity) · [Compact count](screenshots/design-after-3a8c6fb/iphone17pro-light/concurrent-island/audit-p6-19-island-compact-two-tasks.png) · [Expanded names and Stop](screenshots/design-after-3a8c6fb/iphone17pro-light/concurrent-island/audit-p6-19-island-expanded.png) · [Engineer continues](screenshots/design-after-3a8c6fb/iphone17pro-light/concurrent-island/audit-p6-19-island-expanded-after-stop-one.png) |

WidgetKit provides interactive Stop buttons on the Lock Screen and in the expanded Dynamic Island. The compact presentation displays the agent or the count of active turns and the elapsed time. [Apple’s WidgetKit documentation](https://developer.apple.com/documentation/widgetkit/adding-interactivity-to-widgets-and-live-activities)

## Local checks

- The Rust workspace passed with 5,744 tests, zero failures, and six ignored. Workspace Clippy passed with `-D warnings -A clippy::cloned_ref_to_slice_refs`. The lint exception applies to an existing Core test assertion.
- The fixture-backed Swift suite ran 241 tests with zero failures and one TLS skip. The app and Live Activity extension sources passed Swift parsing.
- The host build comparison accepted a merge preserving Marble's sources and detected changes to Marble’s iOS app, host, runtime client, and lockfile. The deployment merge preview for main at 48ddcb4 matched the release tree.
- Formatting, whitespace, and the documentation inventory checks passed.
