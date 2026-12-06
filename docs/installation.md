# Installation and operations

## Requirements

The native browser session needs:

- stable Rust if you build Glass from source;
- Linux or macOS with a supported Rust target; and
- Chrome, Chromium, or Chrome for Testing only for the Chromium/CDP path.

The default native browser runtime does not need a separate browser process.
The optional Chromium/CDP runtime does.

The alternative session can use Firefox or Safari without installing Chrome.
Start Firefox with WebDriver BiDi, or start `safaridriver` on macOS. Then pass
the driver's endpoint to Glass. These runtimes support only the command set in
the [CLI reference](cli.md#alternative-browser-runtimes).

Validate browser behavior in the environment where you deploy Glass.

Windows CI includes the native named-pipe daemon lifecycle certification. The
release line still does not certify native Windows browser rendering or the
interactive Windows TUI as a complete product surface. A successful build does
not prove that uncertified features work on Windows. Glass does not install
Playwright, Firefox, Safari, or another browser runtime.

## Install from source

Build both release executables:

```console
cargo build --package glass-dev --release --locked
```

The executables are `target/release/glass` and
`target/release/glass-browser`; `glass-dev` packages both entry points.

Build, test, and lint the two packages in separate Cargo invocations. Both
packages intentionally publish a binary target named `glass-browser`; asking
Cargo to build every workspace target in one invocation triggers Cargo's
output-filename-collision warning even though installed package ownership is
well-defined. `scripts/check-rust-workspace.sh check|test|clippy` performs the
complete split-package gates without the collision or lost coverage.

Install the local checkout:

```console
cargo install --path crates/glass-dev --locked
glass --help
glass-browser --help

# Browser control plane only
cargo install --path crates/glass-browser --locked
glass-browser --help
```

Install the published crate after a release:

```console
cargo install glass-dev --locked
cargo install glass-browser --locked
```

A from-source install compiles the native browser engine, QuickJS, Tree-sitter
grammars, and bundled SQLite, so it can take a long time on a small machine.
`cargo install` from crates.io uses Cargo's default release profile. A
`--path` install in this repository uses the workspace `release` profile,
which is performance-oriented (`opt-level = 3`, no LTO). Use
`--profile release-size` when you want the smallest official binaries. For
faster local compiles, install `mold` and `sccache` and see
`scripts/cargo-config.local.toml.example` and `scripts/ci-local.sh`.

No published Glass release currently has binary archives; `v0.3.14` is
source-only, so `cargo binstall` cannot install Glass yet. Compile the current
release from crates.io with `cargo install` as above.

Starting with the first tagged release built by the Release binaries workflow,
[cargo-binstall](https://github.com/cargo-bins/cargo-binstall) will be the
fastest way to get the official size-optimized binaries:

```console
cargo binstall glass-dev
cargo binstall glass-browser
```

`glass-dev` provides `glass`, `glass-browser`, and the
`glass-native-content-worker` helper used by the native engine. Install
only one of `glass-dev` or `glass-browser` into a given Cargo root, the
same as with `cargo install`. Archives are named
`glass-<target>.tar.gz` (`.zip` on Windows) and include a matching
`.sha256` file plus a combined `SHA256SUMS` on the Release. Verify a
manual download with `sha256sum -c glass-x86_64-unknown-linux-gnu.tar.gz.sha256`.

Official GNU Linux prebuilt archives require **glibc 2.34 or newer**.
Check your host with `ldd --version` before installing an archive. Older
systems, including RHEL 8, must build from source with a supported Rust
toolchain instead:

```console
cargo install glass-dev --locked
# Or install only the browser control plane:
cargo install glass-browser --locked
```

Source installation links against the host's libraries. Supporting a lower
glibc floor for official binaries requires a separate release-engineering
decision; the current workflow does not provide a compatibility sysroot.

`glass-dev` owns both executable names for the complete product. `glass-browser`
owns only `glass-browser` and exports the `glass_browser` Rust library. Cargo
does not allow both packages to install that same executable into one root.
Choose one package, or remove the existing owner before you switch. `glass-dev`
depends on the exact matching `glass-browser` version. Neither package installs
the separate `glass-core` resident engine or Node.

Glass Core runs resident agents in `glass-dev`. Install the `glass-core`
program separately or set `GLASS_CORE_BINARY` to its path. Run
`glass agent doctor` to see the selected engine and repair steps. See the
[Glass Core resident harness guide](glass-core-harness.md). The engine source
and its standalone installer are now part of this repository; see the
[standalone product guide](glass-core-product.md) for a scoped build and local
install.

Use these explicit ownership transitions; `cargo install --list` shows the
current owner before you change it:

```console
# core only -> full suite
cargo uninstall glass-browser
cargo install glass-dev --locked

# full suite -> newer full suite
cargo install glass-dev --locked --force

# full suite -> core only
cargo uninstall glass-dev
cargo install glass-browser --locked
```

The release smoke additionally exercises Cargo's direct `--force` replacement
in both directions in an isolated root. Uninstall/install is the clearest
interactive route because it leaves no stale package-ownership record.

## Update a Cargo installation

Both installed executables expose the same ownership-aware updater:

```console
# Inspect without modifying the installation
glass update --dry-run

# Update the full suite to the latest registry release
glass update

# A core-only installation uses its available command
glass-browser update
```

`glass update` resolves the Cargo root from the running `<root>/bin/glass`
path, asks Cargo which package owns that binary, verifies the install source,
and runs the equivalent of:

```console
cargo install glass-dev --locked --root /resolved/root
```

`glass-browser update` follows the same process. When `glass-browser` is owned
by `glass-dev`, it updates `glass-dev`; when it is owned by the core-only
package, it updates `glass-browser`. It never installs both packages, changes
the package owner, deletes retained state, updates managed Chromium, or starts
a browser. The full package's exact `glass-browser` dependency keeps both
executables on the same released version.

Options are intentionally small and map to Cargo install semantics:

```console
glass update --version 0.3.4   # select a Cargo-compatible version requirement
glass update --force           # reinstall even when already current
glass update --registry corp   # intentionally use a configured Cargo registry
```

The updater supports binaries tracked by Cargo in their actual install root,
including custom `cargo install --root` locations. It refuses to guess when
the executable is a source build, a manually copied/native-release binary, no
Cargo owner is recorded, both Glass package owners conflict, provenance is
missing, or a Git/path/custom-registry source would silently become crates.io.
Update those installations through their original distribution channel. An
explicit `--registry NAME` authorizes use of that configured Cargo registry
when Cargo provenance is unknown or non-crates.io; it does not infer a registry
name from a URL.

Cargo performs registry resolution, checksum verification, compilation, and
install-record updates. On Linux and macOS Glass waits and returns Cargo's
status. On Windows it starts Cargo and exits so the running executable is not
held open; keep the terminal open until Cargo reports completion. If an update
fails, the prior Cargo-installed executable remains the recovery point in
normal Cargo replacement behavior. Run the printed `cargo install` command
directly when deeper Cargo diagnostics are required.

Package changes are migrations, not updates. Use the explicit core/full
uninstall-install transitions above instead of `--registry`, `--version`, or
`--force` to change owners.

## Fully uninstall Glass

Stop any running TUI, CLI, MCP clients, and owned browser sessions first. If
the local daemon is running, stop it while the full command is still present:

```console
glass daemon stop
```

Inspect Cargo's package records, then uninstall both possible package owners:

```console
cargo install --list
cargo uninstall glass-dev
cargo uninstall glass-browser
```

Normally only one uninstall succeeds because the packages intentionally
compete for the `glass-browser` executable in a Cargo root. “package ... is not
installed” is therefore expected for the other command. If Glass was installed
with `cargo install --root /exact/root`, repeat both uninstall commands with
the same `--root /exact/root`. Repeat this for every custom root used on the
machine.

Refresh the shell's command cache and verify that neither executable resolves:

```console
hash -r
command -v glass
command -v glass-browser
```

Both `command -v` calls should produce no path. PowerShell users can verify
with `Get-Command glass, glass-browser -ErrorAction SilentlyContinue`.

`cargo uninstall` removes package records and installed executables. It does
not remove Glass profiles, knowledge, snapshots, workspaces, results,
development timelines, daemon state, or a managed Chrome for Testing build.
Those may contain authenticated browser data or project history. Back them up
if needed, inspect each resolved path, and only then remove the complete
`glass` directory at each applicable location:

| State class | Linux default | macOS default | Windows default |
|---|---|---|---|
| Configuration and persistent browser profiles | `${XDG_CONFIG_HOME:-$HOME/.config}/glass` | `$HOME/Library/Application Support/glass` | `%APPDATA%\glass` |
| Local data, daemon state, timelines, managed Chromium | `${XDG_DATA_HOME:-$HOME/.local/share}/glass` | `$HOME/Library/Application Support/glass` | `%LOCALAPPDATA%\glass` |
| Diagnostic/result cache | `${XDG_CACHE_HOME:-$HOME/.cache}/glass` | `$HOME/Library/Caches/glass` | `%LOCALAPPDATA%\glass` |
| Abandoned disposable profiles and launch locks | `${TMPDIR:-/tmp}/glass` | `$TMPDIR/glass` | `%TEMP%\glass` |

`GLASS_CONFIG_HOME` changes the first row to
`$GLASS_CONFIG_HOME/glass`. Platform directories can overlap; remove a
resolved path once. Example Linux purge after inspection:

```console
rm -rf -- "${GLASS_CONFIG_HOME:-${XDG_CONFIG_HOME:-$HOME/.config}}/glass"
rm -rf -- "${XDG_DATA_HOME:-$HOME/.local/share}/glass"
rm -rf -- "${XDG_CACHE_HOME:-$HOME/.cache}/glass"
rm -rf -- "${TMPDIR:-/tmp}/glass"
```

Equivalent macOS purge:

```console
rm -rf -- "${GLASS_CONFIG_HOME:-$HOME/Library/Application Support}/glass"
rm -rf -- "$HOME/Library/Application Support/glass"
rm -rf -- "$HOME/Library/Caches/glass"
rm -rf -- "${TMPDIR:-/tmp}/glass"
```

Equivalent PowerShell purge on Windows:

```powershell
$glassPaths = @(
    if ($env:GLASS_CONFIG_HOME) {
        Join-Path $env:GLASS_CONFIG_HOME "glass"
    } else {
        Join-Path $env:APPDATA "glass"
    }
    Join-Path $env:LOCALAPPDATA "glass"
    Join-Path $env:TEMP "glass"
) | Select-Object -Unique

$glassPaths | ForEach-Object {
    if (Test-Path -LiteralPath $_) {
        Remove-Item -LiteralPath $_ -Recurse -Force
    }
}
```

Also remove Glass MCP entries from Claude Code, Codex, or other clients that
were created from `glass mcp-config`; uninstalling a binary cannot edit those
external client configurations. Experiments may have Git worktrees under a
sibling `.glass-REPOSITORY-experiments` directory. Managed task worktrees may
also exist under `.glass/worktrees` inside a project. Inspect them with
`git worktree list` and remove each unwanted worktree with
`git worktree remove /exact/worktree` before deleting the empty directory.
Glass does not automatically remove experiment branches.

Do not delete the shared Cargo registry/cache, a system Chrome installation,
source checkouts, `glass.toml`, or `.glass.toml`: Cargo and other projects may
own them. Removing the local-data directory above does remove Chromium that was
installed specifically by `glass install-chromium`.

## Diagnose an installation

Run the browser-free diagnostic before starting an agent session:

```console
glass doctor
glass doctor --json
```

The JSON report includes stable finding codes, executable and browser paths,
platform, policy and capability status, profile/store visibility, daemon
health, and actionable remediation. It does not mutate a real browser profile
or launch a browser smoke test.

Generate deterministic MCP configuration using the installed executable path:

```console
glass mcp-config --client generic
glass mcp-config --client claude-code
glass mcp-config --client codex
glass mcp-config --print
```

Large diagnostic evidence is stored locally and referenced by result ID:

```console
glass result show RESULT_ID
glass result show RESULT_ID --section trace
glass result purge --older-than 7d
```

## Select a browser

Glass checks these locations in this order:

1. the path from `--chrome-path PATH` or `--chrome`;
2. the Chrome for Testing installation from `glass install-chromium`; and
3. a detected system Chrome or Chromium installation.

Use an explicit path when the browser is in a non-standard location:

```console
glass --chrome-path /opt/chrome/chrome navigate https://example.com
```

Install the Glass-pinned Chrome for Testing build:

```console
glass install-chromium
glass install-chromium --update
```

Chrome for Testing does not currently provide a Linux ARM64 archive. On Linux
ARM64, install a system Chromium build; Glass discovers standard installations
without `--chrome-path`. `glass install-chromium` reports this limitation and
does not create a partial installation. When the discovered browser is confined
Snap Chromium, Glass automatically stores its named browser profiles below
`~/snap/chromium/common/glass/profiles`, where Chromium can access them. An
explicit `GLASS_CONFIG_HOME` remains authoritative.

For the portable alternative runtimes, start the browser driver yourself and
pass its endpoint:

~~~console
# Firefox (WebDriver BiDi)
firefox --remote-debugging-port 9222
glass --browser-runtime firefox \
  --browser-endpoint ws://127.0.0.1:9222/session \
  navigate https://example.com

# macOS Safari (W3C WebDriver)
safaridriver --port 4444
glass --browser-runtime safari \
  --browser-endpoint http://127.0.0.1:4444 \
  navigate https://example.com
~~~

Glass does not launch or own either alternative browser process.

The installer checks the archive size and digest. It extracts the archive in
the Glass process. It publishes the browser only after validation. It does not
require the `unzip` program.

## Start a session

The default browser runtime is Glass's native engine. It does not require a
separate browser process. Bare one-shot native commands are stateless; use a
named native session for multiple commands that share page state:

```console
glass-browser --browser-runtime native session start work
glass-browser --browser-runtime native --session work navigate https://example.com
glass-browser --browser-runtime native --session work observe
glass-browser --browser-runtime native session stop work
```

The Chromium/CDP runtime is explicit. In that mode Glass discovers
Chrome/Chromium, starts it headlessly on its managed CDP port, and uses the
persistent profile `default` unless options say otherwise. Users do not need to
launch Chrome, select an executable, or attach to a port for an ordinary owned
Chromium session:

```console
glass --browser-runtime chromium navigate https://example.com
```

Native sessions use `--profile NAME` for persistent native storage and
`--incognito` for in-memory storage. Chromium uses the same options for its
browser profile. Profile names may contain ASCII letters, digits, `_`, and `-`.

These options are specific to Glass-owned Chromium/CDP startup and are rejected
by the native engine:

|| Option | Result |
|---|---|
|| `--headed` | Show the Chromium window. |
|| `--port PORT` | Use another local CDP port. |

List and manage browser profiles:

```console
glass profiles
glass profiles create work
glass profiles delete work
```

Profile deletion removes the browser data. Do not store other files in a
Glass-managed profile directory.

## Attach to a browser

Glass does not take over an occupied CDP port without an explicit option.

Start Chrome with remote debugging. Then attach:

```console
glass --attach --port 9222 observe
```

If the endpoint has more than one page target, select one:

```console
glass --attach --port 9222 --target-id TARGET_ID observe
```

Attach mode uses the settings of the existing Chrome process. It rejects
`--incognito`, `--headed`, `--chrome-path`, and a non-default named profile.

## Logging

Glass writes diagnostics with `tracing`. Set `RUST_LOG` to change the level:

```console
RUST_LOG=glass=info glass observe
RUST_LOG=glass=debug glass --headed navigate https://example.com
```

CLI results use stdout. Diagnostics use stderr. MCP clients must keep stdout
reserved for protocol messages.

## Use a safety policy

The default `development` policy supports local work. For untrusted input, use
a disposable session and an exact host allowlist:

```console
glass --policy hardened --incognito \
  --policy-allow-host example.com \
  navigate https://example.com
```

Repeat `--policy-allow-host` or `--policy-deny-host` for exact host names or
public IPv4 literals. Glass rejects wildcards, overlapping rules, private
addresses, reserved addresses, and hardened startup without an allow host.

Hardened owned sessions pin allowed host names in Chrome. Hardened attach mode
requires the `attach` capability and IP-literal host rules.

These capabilities require policy decisions:

- `attach`;
- `persistent-profile`;
- `evaluate`;
- `upload`;
- `download`;
- `screenshot`; and
- `raw-cdp`;
- `read-form-values`;
- `read-sensitive-form-values`;
- `read-sensitive-extraction`;
- `coordinate-click`;
- `consent-dismissal`; and
- `declared-agent-identity`.

Use `glass capabilities` for the installed version's status and constraints.
Allow only the capability needed by the operation. Reading form values,
sensitive fields, cookies/storage, or extracted records can expose secrets;
coordinate clicks have no semantic target; consent dismissal supports only
recognized consent UX and is not an anti-bot bypass. Declared agent identity
records identity metadata but does not expand browser authority.

Request one confirmed screenshot:

```console
glass --policy hardened --incognito \
  --policy-allow-host example.com \
  --policy-confirm screenshot --policy-confirm-once screenshot \
  screenshot --output evidence.png
```

Policy flags have the same meaning in CLI, MCP, and TUI sessions. Glass
rejects invalid combinations before it starts Chrome. `raw-cdp` supports an
explicit allow decision. It does not support a confirmation token.

## Deploy Glass

For a deployment:

1. Build on the target platform with
   `cargo build --package glass-dev --release --locked`.
2. Keep Chrome or Chromium current.
3. Keep the CDP endpoint on a trusted local interface.
4. Use a dedicated operating-system account and browser profile.
5. Use `--incognito` when the job does not need persistent login state.
6. Treat screenshots, DOM output, logs, and profiles as sensitive.
7. Stop Glass cleanly so it can close owned Chrome and remove disposable data.

Read [the security policy](../SECURITY.md) for the trust model.
