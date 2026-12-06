# DEVIN-GLASS-1 — unsigned Marble device IPA on Linux

Work from this brief. Do not wait for further instructions. Fill in the
HANDOFF section at the bottom as you go, and end it with `DONE` when an
unsigned device IPA exists.

## Goal

Build an unsigned device IPA (`iphoneos` / `arm64-apple-ios`) on this Linux
OCI box, which Azhar will sign himself with a FlareStore cert (cheap tier, no
JIT). Ad-hoc or no signature is fine; FlareStore re-signs.

This is the first of two apps:

1. **Now — Glass Marble.** The existing iOS scaffold on PR
   [#96](https://github.com/wanazhar/glass/pull/96), branch
   `feat/marble-selfhosted-ios`, head `9e410a16`. App lives in
   `apps/glass-marble-ios`. Bundle id `com.wanazhar.glassmarble`, display name
   Marble, marketing version 0.1.0, deployment target iOS 18.0. SwiftUI + a
   UIKit app delegate, HTTP/SSE client to a self-hosted Marble host. No Rust
   FFI, no WKWebView for the product UI.
2. **Later — a new Glass app** that replaces the glass-core web UI in
   `products/glass-core/web`. There is no iOS scaffold on `main`. Do not start
   App 2 in this brief beyond leaving the Linux Swift SDK reusable for it.

## Current machine state (already checked, do not rediscover unless stale)

- Repo checkout: `/home/ubuntu/work/glass` (origin `wanazhar/glass`). It was
  on `main` at `011e2287` when this brief was written. Fetch
  `origin/feat/marble-selfhosted-ios` (`9e410a16`) and branch from that. Do
  not use `/home/ubuntu/work/glass-hero` or `/home/ubuntu/work/glass-core-nightly`.
- Host Swift 6.4.2 at
  `/usr/local/swift-6.4.2-RELEASE-ubuntu24.04-aarch64` (`ld64.lld` is on that
  toolchain). Go 1.27.4 is available. `xcodebuild`, `xtool`, and `ldid` are
  not on PATH. `swift sdk list` is empty; `~/.swiftpm/swift-sdks` exists and
  is empty. No `darwin.artifactbundle` has been created.
- Keep `/home/ubuntu/work/Xcode_27.2.xip` (2.0G). Do not delete it.
- Already extracted, and **read-only**:
  - `/srv/elektra/local/iPhoneOS.sdk` (CanonicalName `iphoneos27.2`, 236M)
  - `/srv/elektra/local/materials/platform-libs` (35M)
  - `/srv/elektra/local/materials/toolchain-lib` (2.2G)
  - Never write under `/srv/elektra/local`. Never edit `/srv/elektra/elektra.env`
    or any Elektra env/key file. Never print tokens, keys, or pairing files.
- Elektra tooling (read-only; do **not** modify `~/work/elektra`):
  - Source: `~/work/elektra/cmd/elektra-xip`, `elektra-sdk`, `elektra-doctor`
  - Docs: `~/work/elektra/docs/LINUX-IOS-TOOLCHAIN.md` and
    `~/work/elektra/docs/SWIFT-SDK-ARTIFACT-EXPERIMENT.md`
  - The documented `elektra-sdk` flow creates a machine-local artifact bundle
    that identifies itself as `elektra-ios` and targets `arm64-apple-ios`,
    then `swift sdk install` / `swift sdk list`. Build those Go tools into a
    **separate** output directory (for example `~/work/ios-toolchain/bin`),
    not into the Elektra repo. Put the Swift SDK bundle under
    `~/.swiftpm/swift-sdks` or `~/work/ios-toolchain`. Do not write it under
    `/srv/elektra/local`.
- A `maia` tmux session is running a bench on this machine. Do not attach to
  it, send keys to it, or stop it.

## Step A — Darwin/iOS Swift SDK on this host

Set up a Swift SDK that the host Swift 6.4.2 can use to compile for
`arm64-apple-ios`, reusing the extracted SDK and Elektra's commands as
described above.

Verify with a **hello-world SwiftUI app** (a throwaway package under
`~/work/ios-toolchain` or `/tmp`, not inside the Glass repo unless useful as
a fixture you will not commit as a product) that links for `arm64-apple-ios`.
Record the `swift sdk list` name, the `swift build` command that worked, and
how you confirmed the output is Mach-O arm64 iOS (for example `otool` /
`llvm-objdump` / Elektra doctor-style load-command checks).

## Step B — Linux SwiftPM path for Marble, and an unsigned IPA

The scaffold is an Xcode project
(`apps/glass-marble-ios/GlassMarble.xcodeproj`, synchronized `GlassMarble`
source group, scheme `Glass Marble`). Existing CI
(`.github/workflows/glass-marble.yml`) builds the **simulator** unsigned on
`macos-26`. Do **not** break the Xcode project or that macOS CI.

Add a SwiftPM / Linux build path **alongside** the `.xcodeproj`. Add a script
such as `apps/glass-marble-ios/scripts/build-ipa-linux.sh` that:

- Compiles the Marble app for `arm64-apple-ios` / iphoneos (device, not
  simulator).
- Assembles `GlassMarble.app` with the real `Config/Info.plist` values
  (bundle id `com.wanazhar.glassmarble`, display name Marble, version 0.1.0,
  `UILaunchStoryboardName` / launch screen, ATS, microphone and speech
  usage strings, local-network usage, portrait/landscape, arm64).
- Handles compiled storyboards and asset catalogs. If `ibtool` is not
  available on Linux, convert `LaunchScreen.storyboard` to an Info.plist
  `UILaunchScreen` (and keep the storyboard for the Xcode project). Note in
  the HANDOFF exactly how asset catalogs were handled (or what is missing).
  `Main.storyboard` is the first-launch introduction hosted through a
  `UIViewControllerRepresentable`; if it cannot be compiled on Linux, say
  so and choose the smallest fallback that still produces a runnable app
  (document it).
- Packages `Payload/GlassMarble.app` into an unsigned `.ipa`.
- Writes the IPA to
  `~/work/ipa/GlassMarble-<version>-<shortsha>.ipa`
  (version from the marketing version, short sha from the commit you built).

Commit the SwiftPM manifest, the build script, and any small source-layout
changes needed for Linux. Do not commit the IPA, the Swift SDK bundle, Elektra
binaries, or this brief.

## Git

- Work on a **new branch** off `feat/marble-selfhosted-ios`, for example
  `feat/marble-linux-ipa`. Do not commit on `main` or on the review branch
  itself.
- Open a PR if you can; target `feat/marble-selfhosted-ios` or `main`,
  whichever you judge cleanest (the iOS app is not on `main` today, so
  targeting the PR #96 branch is likely cleaner). **Do not merge.**
- Conventional commits authored **and** committed as
  `wanazhar <17683456+wanazhar@users.noreply.github.com>`. Example:
  `git -c user.name='wanazhar' -c user.email='17683456+wanazhar@users.noreply.github.com' commit …`
- No `Co-authored-by`, `Signed-off-by`, `Generated-by`, or other trailers.
  Keep commit bodies empty unless a body is truly needed.
- Do not force-push. Do not commit keys, tokens, pairing files, or
  `DEVIN-GLASS-1.md`.

## Hard boundaries

- Do not edit Elektra's repo. Do not write under `/srv/elektra/local`.
- Do not delete `~/work/Xcode_27.2.xip`.
- Do not touch Glass Hero, glass-core nightly, or the sw glass-core / openai
  routes.
- Do not print API keys, tokens, or credentials.
- Do not start work on the glass-core replacement app in this brief.
- Do not use a Mac runner. The point of this brief is a Linux box IPA. If
  something truly cannot be done without a Mac (for example no way to compile
  the storyboard or assets), **stop**, write a clear note in HANDOFF of what
  you tried and what is blocked, and do not pretend the IPA is done.

## HANDOFF

Update this section as you work. When the unsigned device IPA exists, finish
with a line that is exactly `DONE`.

- SDK id / install path: `elektra-ios` (`swift sdk list`). Bundle created by
  `~/work/ios-toolchain/bin/elektra-sdk` (built with `go build -o` from
  `~/work/elektra`, which is still clean) at `~/work/ios-toolchain/darwin.artifactbundle`,
  then installed with `swift sdk install` into `~/.swiftpm/swift-sdks`. Inputs:
  `/srv/elektra/local/iPhoneOS.sdk`, `materials/platform-libs`,
  `materials/toolchain-lib/swift` and `swift_static`. The generated bundle did not
  work as-is. I fixed it in the bundle only (Elektra source untouched):
  1. `toolset/bin/ld64.lld` now points to `/usr/lib/llvm-18/bin/ld64.lld` (Ubuntu LLVM
     18.1.3). The Swift 6.4.2 toolchain's own ld64.lld refuses to link for iOS
     ("does not support linking for platform iOS").
  2. Added a no-op `toolset/bin/dsymutil` stub. SwiftPM release builds expect the tool
     and there is none on this host.
  3. Added the SwiftUI macro plugins. The iOS 27.2 SwiftUI interface uses
     `#externalMacro(module: "SwiftUIMacros")`, and Apple's plugin for it only runs on
     macOS. I installed OpenAppleMacros v1.4.1 (xtool-org, prebuilt static aarch64
     ELF, a third-party binary downloaded from GitHub): `OpenAppleMacrosServer`, plugin
     stubs, the iPhoneOS.platform `swift-plugin-server` symlink, and
     `Developer/usr/lib/swift/host/plugins`. To make room for these,
     `Developer/usr/lib` changed from one symlink into a real directory of
     per-entry symlinks.
  4. `toolset.json` swiftCompiler extraCLIOptions: added
     `-Xfrontend -enable-cross-import-overlays` (same as xtool).
  5. Added a minimal `Developer/Platforms/iPhoneOS.platform/Info.plist`.
  Two requirements live in the build command rather than the bundle:
  `--build-system native` (the default swiftbuild engine fails with "unable to find
  platform for iphoneos" when there is no Xcode), and
  `-Xlinker -platform_version -Xlinker ios -Xlinker 18.0 -Xlinker 27.2` (without it lld
  writes minos into the sdk field).
- Hello-world verification: `~/work/ios-toolchain/hello`, a SwiftUI `@main` App
  targeting `.iOS("18.0")`. Built with
  `swift build -c release --swift-sdk elektra-ios --build-system native -Xlinker -platform_version -Xlinker ios -Xlinker 18.0 -Xlinker 27.2`.
  `llvm-objdump --macho --private-headers` shows MH_EXECUTE, ARM64,
  LC_BUILD_VERSION `platform ios`, `minos 18.0`, `sdk 27.2`. `--dylibs-used` shows
  SwiftUI, SwiftUICore, UIKit and `/usr/lib/swift/*`.
- Linux build command / script: `apps/glass-marble-ios/scripts/build-ipa-linux.sh`
  (env overrides: SWIFT_SDK_ID, IOS_SDK, TOOLCHAIN_LIB, OUT_DIR), driven by
  `apps/glass-marble-ios/Package.swift`: tools 6.0, Swift 5 language mode, iOS 18,
  executable target `GlassMarble` excluding `Assets.xcassets` and `Base.lproj`. The
  script reads MARKETING_VERSION, CURRENT_PROJECT_VERSION and the bundle id from the
  pbxproj. It fills in `Config/Info.plist` with python plistlib and adds the keys Xcode
  normally injects (CFBundleSupportedPlatforms, MinimumOSVersion 18.0,
  UIDeviceFamily [1,2], and DTPlatform/DTSDK values from SDKSettings.json, giving
  iphoneos27.2 / 24B8118), then writes PkgInfo. The binary has no `@rpath` Swift
  dylibs, because everything is in iOS 18's `/usr/lib/swift`, so there is no
  Frameworks/ directory. The script would bundle such dylibs if any appeared.
  `.xcodeproj` and `.github/workflows/glass-marble.yml` are untouched.
- Storyboard handling: there is no ibtool on Linux. LaunchScreen: the IPA's
  Info.plist drops `UILaunchStoryboardName` and uses `UILaunchScreen = {}`, which
  gives a plain system-background launch screen (dark, because
  UIUserInterfaceStyle=Dark) instead of the "Marble" title on navy. The storyboard
  is kept for Xcode. Main.storyboard: `ConnectIntroductionView` uses the storyboard
  only when `Main.storyboardc` is in the bundle. Otherwise
  `ConnectIntroductionController.loadView()` builds the same scene in code (mark,
  title, body, "Got it" button, same outlets and action, same viewDidLoad styling).
  Before this, a missing storyboard would crash.
- Asset catalog handling: no Assets.car, because actool is Mac-only. AccentColor:
  the app already sets the same tint in code through `window.tintColor` (the dark
  variant is not used). AppIcon: the set has no image, so there is no icon and no
  CFBundleIconName. The device will show a blank icon, which would also be true
  with Xcode until an icon PNG is added.
- IPA path and sha256: `/home/ubuntu/work/ipa/GlassMarble-0.1.0-ba351caa.ipa`
  sha256 `263e3af277efc11f0051a52f53c87a37eab47c2e1f294a9f63ccd43928086817`.
  Contents: `Payload/GlassMarble.app/{GlassMarble, Info.plist, PkgInfo}`.
  The executable is ARM64 EXECUTE, platform ios, minos 18.0, sdk 27.2, with no
  LC_CODE_SIGNATURE, so it is fully unsigned and FlareStore must sign it. Bundle id
  com.wanazhar.glassmarble, display name Marble, 0.1.0 (1).
- Branch, commits, and PR URL: `feat/marble-linux-ipa` off
  `feat/marble-selfhosted-ios@9e410a16`. Commit `ba351caa feat(marble): add Linux
  SwiftPM build path for an unsigned device IPA`, authored and committed by
  wanazhar, with no trailers. PR https://github.com/wanazhar/glass/pull/97 targets
  `feat/marble-selfhosted-ios` and is not merged.
- Blockers or Mac-only leftovers: no blocker for the IPA. These remain:
  - Compiled storyboards and asset catalogs (worked around as above).
  - App icon (none exists in the project).
  - Signing (FlareStore).
  - No device launch test yet.
  - The macOS simulator CI on the PR still needs to come back green.
  - The Swift SDK fixes are machine-local under `~/work/ios-toolchain` and
    `~/.swiftpm`. The bundle can be reused for App 2.
  - The build prints a warning that `--build-system native` is deprecated, plus one
    existing concurrency warning (MarbleStore.swift:84).

DONE
