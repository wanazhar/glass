# Marble iOS build 12 Simulator evidence

The Simulator app and offline Marble fixture host were built from `d555a854d61d4c4a10e4935c288dbe99ec71f4df`. The [unsigned Release IPA](GlassMarble-d555a85.ipa) embeds the same revision. See [build provenance](PROVENANCE-d555a85.txt) for the archive details.

## Light iPad direct chat with the keyboard open

Five fresh runs opened a direct conversation with Engineer, received a 40-line streaming reply, and typed a draft with the software keyboard still open. In each capture, Line 40 and “End of long reply.” are fully visible above the composer. The bottom of the final line cleared the top of the composer by 49 points in every run. Jump to latest was hidden and Send was enabled.

| Device | Captures |
| --- | --- |
| 13-inch iPad Pro, iOS 26.5, light mode | [Run 1](screenshots/design-after-d555a85/ipadpro13-light/run-1.png) · [Run 2](screenshots/design-after-d555a85/ipadpro13-light/run-2.png) · [Run 3](screenshots/design-after-d555a85/ipadpro13-light/run-3.png) · [Run 4](screenshots/design-after-d555a85/ipadpro13-light/run-4.png) · [Run 5](screenshots/design-after-d555a85/ipadpro13-light/run-5.png) |

## History drag and keyboard dismissal

On iPhone SE (3rd generation) in light mode, two drags that moved into earlier text while dismissing the keyboard held the same reading position at 1 and 6 seconds. The recording shows the app responding to Jump and a subsequent deeper drag after dismissal. Dismissing the keyboard from the bottom without dragging preserved follow in three runs.

[One second after dismissal](screenshots/design-after-d555a85/iphonese3-light/mixed-1s.png) · [Six seconds after dismissal](screenshots/design-after-d555a85/iphonese3-light/mixed-6s.png) · [Simulator recording](recordings/design-after-d555a85/iphonese3-light-history-drag.mp4)

Build 12 still shows Jump to latest after a shallow drag on iPhone SE while the final line is readable. The keyboard-up proof for iPad consists of still captures.

The earlier cross-device, light/dark palette and Live Activity evidence is in the [build 11 manifest](MANIFEST-3a8c6fb.md).
