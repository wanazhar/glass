# Native browser journey corpus

The versioned corpus at
[`crates/glass-browser/tests/fixtures/native-journeys-v1.json`](../../crates/glass-browser/tests/fixtures/native-journeys-v1.json)
defines repeatable native-browser journeys. It separates deterministic local
fixtures from optional public, read-only observations. Public journeys must
use bounded timeouts, avoid accounts and state-changing submissions, and
record blocked or denied responses separately from product failures. Reports
retain per-step duration, backend, capability outcome, typed errors, a
sanitized final host/path, allowlisted static title labels, and references to
private diagnostic artifacts. They do not retain raw engine error messages,
query strings, fragments, page dumps, credentials, cookies, or personal data.

The local navigation journey is executed by
`versioned_native_journey_corpus_runs_local_navigation_and_scroll_journey` in
the native integration suite. It resolves link and scroll targets from the
current document and binds actions to that observation revision. Additional
local journeys open an observed image link and assert decoded dimensions plus
painted pixels, and use a disclosure and GET search form to reach and verify a
result page before checking browser history. A responsive duplicate-link
fixture exercises the native semantic API and batch runner: it hides the
small-screen copy, observes the page, and requests the `link` named `library`.
When the target is outside the response's bounded target window, `clickObserved`
performs a unique role and case-insensitive accessible-name-fragment lookup
against a fresh native semantic source
snapshot and dispatches its reference with that revision. Repeated visible
links collapse to one action only when each candidate has the same
privacy-safe destination fingerprint; different destinations remain an
ambiguity error. When a fragment matches multiple visible targets, callers may
provide `nameEquals` to require a case-insensitive exact accessible name from
that same fresh observation; the resolver still reports ambiguity if
multiple exact-name targets point to different destinations. The public
Wikipedia journey uses this selector after its article observation exposed
multiple links containing “computer science.”
The repository's broader authored fixture coverage remains grouped under
`crates/glass-browser/tests/native_engine_tests/`; this corpus is an acceptance entry point, not a
replacement for those focused regressions.

Run the optional network journeys with
`python3 scripts/run-native-journey-corpus.py --public`. The runner uses the
native `glass-browser batch` interface, launches a fresh incognito session per
journey, performs no retries, and writes a redacted JSON report with one-run
and per-step timings and outcomes. The default report is placed in the system
temporary directory with owner-only permissions; pass `--output PATH` to
choose a different private location. A failed journey returns a nonzero exit
code while preserving the report. Reports include the maximum completed
duration per diagnostic stage and bounded static names/counts for stages left
open at process exit; nested stage timings can overlap and are not additive.

`timeoutMs` bounds an individual navigation step. A journey may set
`runnerTimeoutMs` for its total owned process-group deadline (1–600 seconds);
the default remains `timeoutMs + 10 seconds`. This distinction matters for
multi-step pages whose navigation succeeds near its limit but still need time
for observation and semantic actions. The runner keeps completed step results
and marks an interrupted active step when the outer deadline expires, then
terminates and reaps only the process group it launched. The Wikipedia
article-to-subpage journey uses a 360-second outer bound for its seven
read-only steps while retaining its 120-second per-navigation budget. This
gives the complete journey room to run; it does not assert that the native
engine can meet that deadline or convert an interrupted step into a pass.

The public entries cover a deep MDN reference, a Wikipedia article that
asserts the first article title, follows the freshly observed
“Computer science” link by accessible role and name, then checks the second
article URL and title, and a GitHub repository journey
that follows an observed link into the Rust repository's `library` directory.
The MDN image-reference journey targets the deep HTML `img` element page and
waits for at least one complete image with positive intrinsic dimensions. If
that predicate fails, the batch attaches a bounded source-free summary of
image counts, completion state, dimensions, source presence, viewport
visibility, and lazy-load hints. The summary distinguishes unsupported image
DOM primitives, pending/lazy-hinted images, decoded images, and complete
images without dimensions; the last category cannot by itself distinguish a
network fetch failure from a decode failure. Image inspection is capped at
10,000 entries and eight dimension samples. This journey measures decode and
intrinsic dimensions only; it does not claim painted-pixel or screenshot
evidence.

## Native video capability boundary

The native engine currently supports a narrow silent-video path for WebM files
with a VP8 track. `matroska-demuxer` demuxes the container and the pure Rust
`zvidlib-vp8` decoder produces RGBA frames; `canPlayType()` reports `maybe` for
`video/webm` and `video/webm; codecs="vp8"`. The native media clock advances,
pauses, seeks, and selects the decoded frame painted by the display list. An
authored local two-color clip verifies that seeking and elapsed playback show
the blue second frame. This is one deterministic local capability result, not
a claim of broad public-site compatibility.

The decoder is bounded: encoded media remains capped at 16 MiB; VP8 dimensions
at 1280 by 1280; decoded video data at 4 MiB per resource and
4 MiB per document;
and retained frames at 60 per resource and 120 per document. Media outside
those caps or without a VP8 track is not advertised as playable.

The native engine also decodes integer PCM WAV audio (8-, 16-, 24-, or 32-bit)
with one or two channels, sample rates from 8 to 96 kHz, and duration no longer
than 30 seconds. Decoded samples are bounded to 2 MiB minus the 44-byte WAV
header per resource and 4 MiB per document. The Glass Remote View publishes a token-scoped `audio/wav`
artifact with native browser provenance and ordinary user-controlled audio
controls; it does not autoplay or require a sound device on the host. This
lets the user's client play the decoded samples. It does not claim audio is
played through the headless Glass process. Compressed audio, multichannel WAV,
captions, and full media Web IDL behavior remain unsupported. Poster fetch and
paint remains an independent image path.

The decoder dependencies are optional through `glass-browser-core/native-engine`.
[`zvidlib-vp8`](https://docs.rs/zvidlib-vp8/0.5.0) is MIT-licensed and built
with default features disabled, selecting its software decoder across supported
targets. [`matroska-demuxer`](https://docs.rs/matroska-demuxer/0.8.1) is
available under Zlib, MIT, or Apache-2.0. The engine does not invoke a system FFmpeg
binary, link libvpx, or claim an audio output device. The fixture file is a
locally generated two-frame test pattern; FFmpeg is only a fixture-generation
tool and is not a runtime dependency.

An alternative Rust VP8/VP9 candidate inspected earlier was
[`media-codec-vpx`](https://crates.io/crates/media-codec-vpx),
which is MIT/Apache-2.0 licensed, but its `media-codec-vpx-sys` build script uses
`pkg-config` to require system `libvpx` 1.15.2 or later and runs `bindgen` over
the system headers. It does not bundle the decoder. The 25 October development audit found no
`vpx.pc` metadata, and the existing Linux/macOS/Windows release matrix does not
provision libvpx development/runtime packages. Adding the crate as-is would
therefore make native-engine builds depend on an undeclared per-platform
library install; it would still leave WebM demuxing, bounded frame delivery,
playback scheduling, and audio or explicit silent-video policy to implement.
This candidate is not yet a validated distributable route.

### Current dependency and output audit

`symphonia`, FFmpeg bindings, GStreamer, `cpal`, and `rodio` are not part of
this narrow video path. The system `ffmpeg` executable available in this
development environment reports a GPL build with GPL-enabled codecs,
including `libx264`; it is not a runtime dependency or redistributable decoder
choice. FFmpeg's [license guidance](https://www.ffmpeg.org/legal.html)
distinguishes its LGPL build from optional GPL components. The chosen VP8
software decoder and WebM demuxer are Rust crates with permissive licenses and
need no system multimedia package.

## Coverage map

| Journey surface | Evidence source | Current status |
|---|---|---|
| Multi-page navigation and history | `versioned_native_journey_corpus_runs_local_navigation_and_scroll_journey` | Pass: observed link, detail content, back/forward, and a fresh revision-bound nested-scroll target |
| Observed nested scroll container | Versioned local journey | Pass: bounded `scrollTargets` expose revision-bound references; `scrollTargetObserved` requires an explicit name or tag selector and reports compact available targets on a miss |
| Image gallery to full image | `versioned_native_image_journey_opens_and_paints_full_image` | Local fixture asserts observed link navigation, decode completion, intrinsic dimensions, and actual raster pixels |
| Search, disclosure, and GET form | `versioned_native_disclosure_search_form_and_history_journey` | Local fixture asserts disclosure state, typed query, result URL/content, and back navigation |
| Responsive duplicate links | `versioned_native_journey_selects_observed_responsive_duplicate_by_region` | Pass: region-scoped selector resolves one of two identical destination links and follows its revision-bound target to asserted content |
| Public repository subpage | `public-github-repository-and-observed-directory` | Covered by the versioned public read-only journey |
| Public documentation page scroll | `public-svelte-documentation-page-scroll` | Covered by the versioned public read-only journey |
| Silent WebM/VP8 video decoding and playback | `native_webm_vp8_play_pause_seek_paints_decoded_video_frame` plus `native_webm_vp8_decodes_bounded_real_rgba_frames` | Pass: local authored clip verifies two decoded colors, 1 s metadata, capability, elapsed playback, pause, seek, and painted frame |
| Public YouTube content and links | Bounded current-source observation | Unverified: the page reached a sign-in gate before content or links could be verified. No account, login, or gate bypass was used. |
| Public YouTube playback | No passing public-site playback result | Unverified. The local VP8 fixture does not establish YouTube playback; require decoded-frame progression and pause/seek evidence before claiming it. |
| WAV decode and client-side audio playback | `local-audio-wav-decode-and-client-playback`, `native_local_data_media_loads_during_navigation`, and `wav_artifact_is_token_scoped_current_only_and_user_controlled` | Pass: authored 250 ms sine wave becomes bounded non-silent PCM, then a non-autoplay WAV artifact is served to the client's audio controls; no host sound device required |
| Dynamic disclosure, search form, and result history | `versioned_native_disclosure_search_form_and_history_journey` | Pass: click an observed disclosure control, verify hidden-state/content update, type a GET query, verify result URL/content, and go back |
| Menus, frames, SPA routes, and additional form patterns | Focused authored fixture tests under `crates/glass-browser/tests/native_engine_tests/` | Add journeys where a measured gap is demonstrated |

This corpus does not assert universal compatibility with public websites.
