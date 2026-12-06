# Glass iOS alpha — full web-UI parity plan

Status: plan only. No Glass iOS code exists. Revised 21 Nov 2026 (DEVIN-GLASS-2,
Part C) after Azhar's review: "for glass alpha. cover everything that the webUI
has. i want everything." **The alpha ships every feature of
`products/glass-core/web`. Nothing is deferred to "later".** The earlier v1/later
split is withdrawn.

Sources read for this revision (not memory): `products/glass-core/web/src/*`
(`index.html`, `app.js`, `workflows.js`, `settings.js`, `desktop.js`,
`desktop-updates.js`, `owner-auth.js`, `activity.js`, `agent-ui.js`,
`teammate-status.js`, `command-results.js`, `drafts.js`, `notifications.js`,
`file-tree.js`, `math.js`, `mermaid.js`, `syntax.js`, `pdf.js`,
`reasoning-reader.js`, `theme-chrome.js`, `web-diagnostics.js`, `boot.js`,
`shell-update.js`, `select.js`, `sw.js`), the gateway router in
`crates/glass-core/src/connect.rs` (and `web_commands.rs`, `web_settings.rs`,
`navigation.rs`, `desktop*.rs`), and `products/glass-core/docs/connect.md`.

## 1. Product shape

- Native SwiftUI + UIKit client of the `gc connect` gateway. GC owns threads,
  execution, tools, logs, settings, and the desktop; the app is a surface, like
  the web client. It contains no model loop, provider credentials, or tool
  executor.
- Bundle id `com.wanazhar.glass`, display name **Glass**, module `GlassApp`,
  version 0.1.0-alpha, iOS 18.0+, iPhone + iPad, all orientations.
- Lives at `apps/glass-ios/` with the Marble layout: Xcode project (for Mac
  users), `Package.swift` for the Linux path, `Config/Info.plist`,
  `scripts/build-ipa-linux.sh`, `scripts/test-linux.sh`, Linux-compilable
  `GlassApp/Core/`.
- Shares `apps/shared/GlassClientKit` with Marble (§5).

## 2. Gateway surface (from `connect.rs`)

| Route | Method | Web user (source) |
| --- | --- | --- |
| `/api/local` | POST | owner-auth.js / app.js (exchange bootstrap → owner capability) |
| `/api/status` | GET | app.js (startup, `/status`) |
| `/api/threads?…` | GET | app.js (sidebar, search, project scope, paging) |
| `/api/new` | POST | app.js (new thread in workspace) |
| `/api/open`, `/api/close` | POST | app.js (attach, release chat, switch) |
| `/api/history?id&before&compact` | GET | app.js (timeline paging) |
| `/api/history-record`, `/api/activity-text`, `/api/activity-location` | GET | app.js / workflows.js (large saved output, reasoning reader, jump to activity) |
| `/api/events?id` (SSE, `Last-Event-ID: epoch:seq`) | GET | app.js (live feed; `reset` snapshots) |
| `/api/send` (`prompt`/`steer`/`cancel`/`cancel_command`/`control`/`answer`/`command`) | POST | app.js, workflows.js |
| `/api/commands`, `/api/command` | GET/POST | app.js (palette catalogue, local inspection) |
| `/api/context?…` | GET | app.js (context chips, active context) |
| `/api/usage?path` | GET | app.js (disk usage in Files list view) |
| `/api/browse?path`, `/api/file`, `/api/edit` | GET/POST | app.js, file-tree.js, workflows.js (files, preview, editor) |
| `/api/changes` | GET (+ command transport for stage/unstage/discard) | workflows.js (Changes) |
| `/api/upload`, `/api/attachment` | POST/GET | owner-auth.js, workflows.js, app.js (uploads, attachment chips) |
| `/api/artifact` | POST | app.js (interactive HTML run) |
| `/api/export?id` | GET | app.js (Markdown export) |
| `/api/upgrade` | POST | app.js (restart idle worker on installed binary) |
| `/api/agents`, `/api/agent`, `/api/agent-events` | GET | workflows.js, teammate-status.js, desktop.js |
| `/api/settings` | GET/POST | settings.js (all six sections) |
| `/api/secret` | POST | app.js (secret interaction) |
| `/api/diagnostics` | GET | app.js / web-diagnostics.js |
| `/api/desktop/status`, `/session`, `/profile`, `/lease`, `/input`, `/stream`, `/frame`, `/updates` | GET/POST | desktop.js, desktop-updates.js |

Feed event vocabulary the timeline must decode (from `app.js` switch arms):
`assistant`, `user`, `text`, `reasoning`, `tool`, `tool_call`, `call`, `bash`,
`tool_end`, `image`, `turn_start`, `waiting`, `state`, `queued`, `steering`,
`retrying`, `replay`, `duplicate`, `done`, `error`, `provider_error`,
`provider_notice`, `interaction`, `interaction_done`, `control`, `meta`,
`custom`, `disconnected`, `command_catalogue`, `command_queued`,
`command_start`, `command_result`, `command_done`. Interaction request kinds:
`approval`, `text`, `textarea`, `secret`, `link`, `directory`, `special`.
Command form field kinds from `web_commands.rs`: `text`, `textarea`, `number`,
`list`, `path`, `file`, `password`, `secret`, `url`, `confirm`, plus selects.

## 3. Parity matrix

Milestones are defined in §6. Test ids: **U** = Linux `swift test` (host
Swift), **E** = live gateway harness on OCI (§7), **I** = IPA structural check,
**D** = on-device manual check by Azhar after FlareStore signing.

| # | Web feature (source) | API routes | Native screen / component | M | Test |
| --- | --- | --- | --- | --- | --- |
| 1 | Launch screen, status, detail, Retry (`index.html#launch`, `boot.js`, `launch.css`) | `/api/status`, `/api/threads` (parallel) | `UILaunchScreen` (Glass cube on brand bg) → `BootView` with live status, slow-load copy, Retry, error detail | M1 | U (boot state machine), E (status+threads concurrently), I, D |
| 2 | Shell update / cohorts (`shell-update.js`, `sw.js`) | `build.json` | Not applicable natively (App Store–style binary). Equivalent: gateway/app compatibility check on `/api/status` and an "update the app" banner when the gateway reports newer protocol | M1 | U |
| 3 | Pair / owner unlock, masked link entry, cut-off link explanation (`owner-auth.js`, `app.js`) | `/api/local`, header `X-Glass-Owner-Capability` | `PairView`: paste/scan owner link, masked; parse compact (22-char) and full bootstrap; cut-off detection; Keychain store per origin; re-pair on `ownerAuthRequired` | M0 | U (link parsing, header building), E (local-mode exchange), D |
| 4 | Sidebar: threads grouped by project, disclosure, counts (`#threads`, `#thread-count`, `#more-threads`) | `/api/threads` (paged) | `ThreadSidebar` (`NavigationSplitView` sidebar; drawer on iPhone), grouped sections, "More threads" paging | M1 | U (grouping, paging cursor), E |
| 5 | Thread search (`#search`) | `/api/threads?q=` | `.searchable` on sidebar, debounced | M1 | U, E |
| 6 | Project filter (`#project-scope`) | `/api/threads?…` | Project scope picker | M1 | U, E |
| 7 | New thread + welcome (`#new`, `#welcome-new`, `#welcome-files`) | `/api/new`, `/api/open`, `/api/browse` | New-thread sheet with workspace picker (browse dirs); Welcome view with New / Browse files | M1 | E |
| 8 | Unassigned / read-only archives, "History only" (connect.md) | `/api/open`, `/api/history` | Read-only banner, sending disabled, Reconnect action | M2 | E, U |
| 9 | Timeline: history paging, Earlier, reading position (`app.js` `historyNow`) | `/api/history?before&compact=1` | `TranscriptView` (UICollectionView-backed list for long threads), prepend keeps position | M2 | U (paging merge), E |
| 10 | Live feed with resume/reset (`app.js`, `owner-auth.js ownerEventSource`) | `/api/events` + `Last-Event-ID` | `EventStreamClient` (shared kit): resume, epoch reset → authoritative snapshot, backoff, foreground/NWPath reconnect | M2 | U (SSE + reset logic, fixture corpus), E (reconnect + forced reset) |
| 11 | Markdown rendering (`app.js`) | — | `MarkdownView` on `swift-markdown` (cmark-gfm) AST → SwiftUI/TextKit; tables, task lists, links, block quotes; streaming keeps completed blocks | M2 | U (AST → view-model snapshots) |
| 12 | Syntax highlighting (`syntax.js`, highlight.js common) | — | `CodeBlockView`: bundled `highlight.js` run in **JavaScriptCore** (no web view, offline) → token ranges → `AttributedString`; filename, line numbers, diff counts, copy | M3 | U (tokeniser bridge on Linux is n/a → unit-test the token→attribute mapping with recorded token JSON), D |
| 13 | Math (`math.js`, KaTeX) | — | `MathView` with **SwiftMath** (CoreText LaTeX renderer, offline); fall back to source text with "unsupported" chip for macros it lacks | M3 | U (delimiter extraction), D |
| 14 | Mermaid (`mermaid.js`) | — | **Needs a web engine.** Bundled `mermaid.js` in an isolated, offline, non-persistent `WKWebView` used only as an off-screen renderer → SVG/PNG snapshot shown natively; no network (content rule list blocks all loads). Flagged §8 | M3 | D, U (diagram extraction) |
| 15 | PDF preview (`pdf.js`, pdf.js) | `/api/file` | `PDFKit` `PDFView` from fetched bytes, page nav, search | M3 | E (bytes fetch), D |
| 16 | Image results, attachments preview (`agent-ui.js attachmentPreview`) | `/api/file`, `/api/attachment` | `AsyncImage`-style authenticated loader (capability header, no credential URLs), zoomable viewer | M3 | E, D |
| 17 | Text/file preview, expanded source, download (`#preview`, `#download`) | `/api/file` | `PreviewView` (text, code, image, PDF, HTML static), share/save via share sheet | M3 | E, D |
| 18 | Interactive HTML ("Run scripts") (connect.md, `app.js`) | `/api/artifact` | **Needs a web engine.** Static HTML first (scripts disabled, `WKWebView` with JS off); "Run scripts" loads the gateway-served sandbox document in an isolated `WKWebView` (non-persistent store, no bridge). Flagged §8 | M3 | E (artifact POST), D |
| 19 | Activity disclosure: tool calls + reasoning collapsed, live indicator, counts (`activity.js`, `activity-disclosure.js`) | events | `ActivityRow` with expandable tool inputs/results, elapsed time, failure count, remembered expansion | M2 | U (activity grouping from fixture events) |
| 20 | Search traces / recorded sources (`activity.js recordedSources`) | events | Source list inside activity, no favicon fetch | M2 | U |
| 21 | Task checklist inline, phases, blocked reasons, collapse (`agent-ui.js renderChecklist`, `#task-checklist`) | events, `command todo` | `ChecklistView` | M2 | U, E |
| 22 | Input needed / interactions: approval, text, textarea, link, directory, special (`#interaction`, `app.js` 2320–2470) | `/api/send` `answer` | `InteractionCard` per kind; directory kind uses browse picker | M2 | U (decoding each kind), E (approval round trip with a real tool request) |
| 23 | Secret interaction (`app.js`, `/api/secret`, `gc connect secret-link`) | `/api/secret`, `X-Glass-Secret-Capability` | `SecretEntrySheet`: masked, shows purpose + HTTPS destination; secret capability from a separately pasted secret link, kept **in memory only** (never Keychain), HTTPS only | M9 | U (link + header rules), E (only with HTTPS, see §8), D |
| 24 | Composer: send, steer vs queue send-mode, stop (`#prompt`, `#send-mode`, `#stop`, `#send`) | `/api/send` `prompt`/`steer`/`cancel` | `ComposerView` with mode toggle while active, Stop | M2 | E (send, steer, cancel) |
| 25 | Composer: model picker (`#model`, app.js 4930) | command transport `model` | Model menu populated from command result | M4 | E |
| 26 | Composer: execution profile (`#profile`) | command transport `profiles` | Profile menu | M4 | E |
| 27 | Composer: attach files / paste images, previews, measured progress, cancel, remove (`#attach`, `#upload-previews`, `#context-chips`) | `/api/upload`, command `attach`, `/api/attachment` | PhotosPicker + document picker + paste; `URLSessionUploadTask` with progress/cancel; attachment chips | M5 | E (upload text ≤32 KiB + image ≤8 MiB, cancel), D |
| 28 | Dictate (`#voice-input`) | — | On-device `SFSpeechRecognizer` appends to draft on user action | M5 | D |
| 29 | Context inspection, chips (`#context-toggle`) | `/api/context`, command `context` | `ContextSheet`: active snapshots, remove from future requests, usage unknown when unreported | M4 | E |
| 30 | Drafts per thread, 24 drafts/30 days/60k chars (`drafts.js`) | — | `DraftStore` (file-backed, same limits), never auto-submits | M2 | U |
| 31 | Draft editor overlay (`#draft-editor`) | — | Full-screen draft editor sheet | M2 | D |
| 32 | Quote / Branch / edit sent message (`app.js` 780–830) | command `quote`, `branch` | Message context menu: Quote, Branch (restores text for review) | M4 | E |
| 33 | Release chat / Take control / handoff (`#handoff`, `#ownership`) | `/api/close`, `/api/send` `control` | Ownership banner, Release chat, Take control | M2 | E |
| 34 | Latest / follow, notices (`#latest`, `#notice`) | — | Follow toggle, notice toasts | M2 | D |
| 35 | Thread details / reasoning reader with own cursor, Earlier reasoning, Latest (`#details`, `reasoning-reader.js`) | `/api/history`, `/api/history-record`, `/api/activity-text` | `DetailsSheet` with Reasoning tab, bounded batches, "Read full saved reasoning" | M3 | U (batch bounds), E |
| 36 | Large saved output paging (connect.md) | `/api/history-record`, `/api/activity-text`, `/api/activity-location` | Paged reader (128 KiB pages) | M3 | E |
| 37 | Command palette: catalogue, search, categories, help (`#commands`, `/help`, `/guidance`) | `/api/commands` | `CommandPalette` (search, sections, keyboard nav on iPad hardware keyboards) | M4 | U (catalogue decoding), E |
| 38 | Command forms + results, cancellation, receipts (`#command-view`, `command-results.js`) | `/api/command`, `/api/send` `command`/`cancel_command` | **Generic** `CommandFormView` rendered from field descriptors (all field kinds in §2) + `CommandResultView` (rows, lists, multiline, diffs, local filter) | M4 | U (descriptor → form model for every catalogue entry recorded from a live gateway), E (run a read-only command, a model command with cancel) |
| 39 | Usage (`#usage`, `/usage`) | command `usage` | Usage view (tokens, cache, known cost; "unreported" stays explicit) | M4 | E |
| 40 | Status (`/status`) | `/api/status`, command `status` | Status view in Settings and palette | M4 | E |
| 41 | Export (connect.md) | `/api/export?id` | Share sheet with Markdown file | M4 | E (Markdown returned) |
| 42 | Restart idle worker / upgrade (connect.md) | `/api/upgrade` | Confirmation sheet, waits for idle, reconnects | M4 | E |
| 43 | Handoff command (`/handoff`) | command `handoff` | Through generic command forms; import confirmation | M4 | E |
| 44 | File browser: lazy tree, arrow keys, List view with disk usage (`#files-toggle`, `file-tree.js`) | `/api/browse`, `/api/usage` | `FilesView` (outline + list modes, usage bars) | M5 | E |
| 45 | File editor ≤32 KiB, stale revision rejected, discard prompt (connect.md, workflows.js) | `/api/edit` (GET/POST) | `FileEditorView` (TextKit 2), revision check, unsaved-changes guard | M5 | E (edit + stale rejection) |
| 46 | Change review: staged/working tree, hunks, stage/unstage/discard, binary/rename whole-file (`#changes-toggle`, workflows.js) | `/api/changes`, command `git`/`file` | `ChangesView` with diff renderer, per-hunk actions, confirm discard | M5 | E (in a scratch git workspace) |
| 47 | Work view: tasks + teammates, create/complete tasks (`#work-toggle`, workflows.js) | `/api/agents`, command `tasks`/`task-finish`/`task-release` | `WorkView` | M6 | E |
| 48 | Queue view: live request ids vs saved follow-ups, saved-* edit/reorder/promote/remove, queue-run (`#queue-toggle`) | command `queue` | `QueueView` | M6 | E |
| 49 | Teammates live status chips, Parked/Working, report delivery states (`teammate-status.js`, `#teammate-status`) | `/api/agents`, `/api/agent-events` | `TeammateChips` above composer + detail | M6 | U (status mapping), E |
| 50 | Teammate transcript inspection modal (`agent-transcript.js`) | `/api/agent`, `/api/agent-events` | `TeammateTranscriptSheet` | M6 | E |
| 51 | Resume delegation (Work → Resume delegation) | command `agents` | Button in WorkView | M6 | E |
| 52 | Settings: General (connection default, model, provider, endpoint, max tokens, reasoning, pacing, image input, spending) (`settings.js`) | `/api/settings` (`preference`, `connection-use`, `connection-model`) | `SettingsView` → General | M7 | U (revision handling), E |
| 53 | Settings: Connections (list, model, use as default, remove, add, Connect ChatGPT OAuth + callback) | `/api/settings` (`connection-add`, `connection-remove`, `oauth`, `callback`) | Connections section; OAuth opens `ASWebAuthenticationSession`/Safari, user pastes final callback URL as the web does | M7 | E (add/remove a dummy connection on an isolated gateway) |
| 54 | Settings: Tools & skills (mods, extensions, skills folder) | `/api/settings` (`preference mods`, `extension`) | Tools section | M7 | E |
| 55 | Settings: Instructions (global, profiles create/assign/delete, profile model/instructions) | `/api/settings` (`profile*`) | Instructions section | M7 | E |
| 56 | Settings: Appearance (theme System/Light/Dark, activity animation, tool card density) (`settings.js looks`, `theme-chrome.js`) | local only | Appearance section, `@AppStorage` | M1 (theme), M7 (rest) | U |
| 57 | Settings: Advanced (execution profile, shell confinement, managed lock) | `/api/settings` | Advanced section | M7 | E |
| 58 | Settings search, unsaved guard, refresh values (`settings.js`) | `/api/settings` | Search across sections, discard prompt, refresh | M7 | U |
| 59 | Theme toggle in sidebar (`#theme`) | local | Toolbar theme toggle | M1 | U |
| 60 | Notifications: completion/failure/input needed while connected; tap opens thread (`notifications.js`, `#notifications`) | events | `UNUserNotificationCenter` local notifications from the live feed, opt-in toggle; same no-background-push limit as the web | M9 | U (attention rules), D |
| 61 | Diagnostics report `/diagnostics` (`/layout` alias): timings, errors, host snapshot, copy/download (`web-diagnostics.js`) | `/api/diagnostics` | `DiagnosticsView`: client timings, last 64 classified errors, host snapshot; copy / share JSON | M9 | U (redaction rules), E |
| 62 | Shared desktop: status, start/stop, environment picker, quick/reusable presets, resolution, profile delete (`desktop.js`) | `/api/desktop/status`, `/session`, `/profile` | `DesktopView` controls | M8 | E (status/session on an isolated gateway with desktop support) |
| 63 | Desktop lease take/return, owner display (`#desktop-take`, `#desktop-return`) | `/api/desktop/lease` | Lease controls | M8 | E |
| 64 | Desktop frame stream + snapshot fallback + tile updates (`desktop.js`, `desktop-updates.js`) | `/api/desktop/stream` (`application/octet-stream`, `--glassframe` JPEG parts), `/frame`, `/updates` (full JPEG + PNG/JPEG tiles) | `DesktopStreamClient`: URLSession byte stream, boundary parser, ImageIO decode off-main, newest-frame-wins, tile compositing into a `CGContext` backing layer, fallback to `/frame` polling | M8 | U (boundary parser + tile compositor with recorded fixtures), E |
| 65 | Desktop input: touch vs trackpad modes, drag mode, view reset, modifiers (Ctrl/Alt), shortcuts, arrow keys, keyboard row, send text (`#desktop-*`) | `/api/desktop/input` | Gesture → input mapping (tap/click, two-finger scroll, long-press drag, trackpad relative pointer), hardware keyboard via `pressesBegan`/`UIKeyCommand`, soft keyboard via hidden text field, modifier toggles | M8 | U (coordinate mapping), D |
| 66 | Accessibility & phone layout: safe areas, keyboard insets, reduced motion, 16pt inputs (connect.md) | — | Dynamic Type, VoiceOver labels from the web `aria-label`s, reduce motion | M9 | D |
| 67 | Connection indicator (`#connection`) | events | Status chip | M2 | U |
| 68 | Workspace location / name, thread origin label (`#workspace-location`, `#thread-origin`) | `/api/open` | Header subtitle | M2 | E |

Web-only mechanisms with no user-visible feature to port: service worker
caching, `?version=` asset cohorts, the custom `<select>` enhancer
(`select.js` — native pickers replace it), and CSS theme-head scripts. They are
replaced by native equivalents noted in rows 2 and 56, not dropped features.

## 4. Auth and transport

- Remote Connect requires the host owner's Tailscale identity (the
  `Tailscale-User-Login` header added by Tailscale's proxy) **and**
  `X-Glass-Owner-Capability` = HMAC(master token, origin). The app never holds
  the master token.
- Pairing: paste/scan the private owner link → parse origin + fragment →
  `POST /api/local {"token"}` with `Origin` = link origin and JSON content type
  → store `ownerCapability` in Keychain (`AfterFirstUnlockThisDeviceOnly`).
  Capability rotates whenever Connect restarts; 403 `ownerAuthRequired` → Pair.
- Every `/api/*` call sends the capability; mutations send `Origin`. Streams
  (events, desktop) use authenticated requests, never credential URLs.
- Secret capability is separate, HTTPS only, memory only.

## 5. Shared Swift package with Marble

`apps/shared/GlassClientKit` (SwiftPM library; builds with host Swift on Linux
and with `elektra-ios`): `HostEndpoint` (parse/normalise, tailnet detection),
`CredentialStore` (Keychain on iOS, in-memory on Linux), `HTTPTransport`
(pluggable auth: Marble Bearer / Glass capability + Origin; error mapping),
`SSEParser` + `EventStreamClient` (resume, backoff, lifecycle + NWPath
triggers), `MultipartFrameParser` (for the desktop stream), connection-state
model. Models and routes stay per app. Extraction source: Marble Alpha 1's
Linux-tested `GlassMarble/Core` (endpoint, transport, SSE, compatibility).

## 6. Milestones (all inside the alpha)

| M | Content (matrix rows) | Gate on OCI |
| --- | --- | --- |
| M0 | Shared kit extraction; pairing (3); auth spike; record fixture corpora (events, commands catalogue, settings, desktop stream) from an isolated gateway | Marble tests still green; `swift test` kit; harness exchanges capability in local mode; spike result recorded |
| M1 | Launch/boot (1, 2), sidebar/search/filter/new (4–7), theme (56 theme, 59), Settings shell | U + E + IPA I-checks |
| M2 | Timeline + live feed (8–11, 19–22, 24, 30, 31, 33, 34, 67, 68) | U + E (send, stream, steer, cancel, approval, reconnect/reset) |
| M3 | Rich rendering + previews + reasoning (12–18, 35, 36) | U + E (file/PDF/artifact fetch) |
| M4 | Commands + composer pickers + usage/status/export/upgrade/handoff/quote/branch (25, 26, 29, 32, 37–43) | U (every catalogue entry renders a form) + E |
| M5 | Files, editor, changes, uploads, dictation (27, 28, 44–46) | E in a scratch git workspace |
| M6 | Work, queue, teammates (47–51) | E with a teammate-capable thread |
| M7 | Settings, all sections (52–58) | E on an isolated gateway config |
| M8 | Shared desktop (62–65) | U (stream parser) + E if the OCI box can host a desktop session; otherwise D only (recorded) |
| M9 | Secret entry, notifications, diagnostics, accessibility (23, 60, 61, 66); alpha IPA | Full U + E suite; IPA I-checks; D checklist to Azhar |

Sequencing note: everything ships in one alpha. Milestones are build order and
test gates, not scope cuts.

## 7. Test plan (OCI only, no GitHub Actions)

1. **U** — `scripts/test-linux.sh` (host Swift) for GlassClientKit and
   `GlassApp/Core`: link parsing, request/header building, SSE + reset,
   multipart frame parser, tile compositor math, command-descriptor → form
   models (every recorded catalogue entry), settings revision handling,
   attention/notification rules, diagnostics redaction, markdown AST view
   models, fixture decoding for every event type in §2.
2. **E** — `scripts/e2e-glass-connect` (Swift executable on host Swift, same
   kit code) against an **isolated** `gc connect --local` (own data dir, own
   config, scratch git workspace) on OCI: one scenario per matrix row tagged E.
   Remote-mode specifics (Tailscale identity + capability) run only after the
   Tailscale Serve open item is approved (§8).
3. Existing `python3 scripts/smoke-connect.py` keeps covering the gateway.
4. **I** — IPA checks: arm64 iphoneos Mach-O (platform ios, minos 18.0, sdk
   27.2), unsigned, bundle id, icons, `UILaunchScreen`, bundled offline JS
   resources (highlight.js, mermaid.js) present and no remote URLs in them.
5. **D** — per-milestone device checklist for Azhar after FlareStore signing.

## 8. Hard items, native approach, and flags

| Item | Approach | Flag |
| --- | --- | --- |
| Markdown | `swift-markdown` (cmark-gfm, C + Swift). Verify it cross-compiles with `elektra-ios` in M0 | Toolchain risk only |
| Syntax highlighting | Bundled highlight.js in JavaScriptCore (native framework, no web view) → token ranges | None |
| Math | SwiftMath (CoreText); unsupported macros show source | Coverage gap vs KaTeX possible |
| **Mermaid** | No native Mermaid layout engine exists. Offline bundled mermaid.js in an isolated off-screen `WKWebView` → snapshot | **Needs a web engine** (renderer only). Alternative: a gateway-side render endpoint (gateway change). Azhar to choose |
| **Interactive HTML artifacts** | Inherently HTML+JS; isolated `WKWebView`, non-persistent, no bridge | **Needs a web view**; same security posture as the web sandbox |
| PDF | PDFKit | None |
| Desktop stream | URLSession byte stream + custom `--glassframe` boundary parser + ImageIO; tiles composited natively | None; performance to be measured on device |
| Desktop keyboard | Hardware: `pressesBegan`/`UIKeyCommand`; soft keyboard: hidden text field + "Send text" | IME edge cases |
| OAuth (Connect ChatGPT) | Open `authorize_url` externally; user pastes final localhost callback URL (same as web) | None |
| Dictation | On-device `SFSpeechRecognizer` | Needs mic + speech usage strings |
| Background notifications | Local notifications while connected (parity with web, which has no background push) | APNs would need a gateway change + `aps-environment` |

## 9. Open items for Azhar

1. **Auth / Origin for a native client.** Connect's checks are browser-shaped
   (`Origin`, `Host`, `sec-fetch-site`, Tailscale identity header). M0 must prove
   `URLSession` requests through Tailscale Serve pass them. If not, a reviewed
   gateway change in `connect.rs` (an explicit native-client origin) is needed
   — the app will not weaken the checks.
2. **Tailscale HTTPS (Serve) approval.** Remote Connect, secret entry, and the
   remote-mode E tests need Tailscale Serve with tailnet HTTPS enabled. No
   Tailscale config was changed for this plan. Needs Azhar's approval.
3. **Web engine for Mermaid and interactive HTML.** Approve the isolated,
   offline `WKWebView` renderers, or fund gateway-side rendering instead.
4. **Desktop testing.** Confirm whether the OCI box may host a desktop session
   for E tests (M8); otherwise desktop is verified on device only.

## 10. Build path reuse

Same machine-local `elektra-ios` SDK (`~/work/ios-toolchain`, `~/.swiftpm`),
same `build-ipa-linux.sh` pattern as Marble (SwiftPM release, generated
Info.plist, loose icon PNGs via `CFBundleIcons`, `UILaunchScreen` image,
unsigned `Payload/` zip to `~/work/ipa/Glass-<version>-<sha>.ipa`), shared
helpers factored into `apps/shared/scripts/` once both apps use them. Offline
JS resources (highlight.js, mermaid.js) are vendored at pinned versions from
the web client's lockfile and copied as loose bundle resources.
