<div align="center">
  <img src="/assets/images/Halftone Dots2x.png" alt="Wax Logo" width="200" />
</div>

# Wax

**Fast, Homebrew-compatible package manager — instant search, parallel installs.**

Wax searches a local index of Homebrew formulae and casks, downloads bottles in parallel, and supports third-party taps. See [Performance](#performance) for measured command times.

## Quick Start

**Install (Linux and macOS):**

```bash
curl -fsSL https://raw.githubusercontent.com/plyght/wax/master/install.sh | bash
```

**Then run:**

```bash
wax update            # fetch the formula/cask index
wax search nginx      # search formulae and casks
wax install tree      # install a package
```

Windows one-liner, Cargo, and source builds are covered in [Installation](#installation).

## Overview

Wax reads Homebrew's JSON API for the core catalog. It checks local tap files for changes without starting Git when the index is current. Automatic installs and upgrades reuse successful tap fetches for an hour. Run `wax tap update <user/repo>` to refresh a tap sooner.

## Features

- **Local queries**: Search formulae and casks from the same index snapshot
- **Intelligent Auto-Detection**: Automatically detects formulae vs casks - no need to specify `--cask` flags
- **Parallel Operations**: Concurrent downloads with individual progress tracking for each package
- **Full Cask Support**: Install, uninstall, upgrade, and manage GUI applications seamlessly
- **Source Building**: Automatic fallback to source compilation when bottles unavailable, with support for Autotools, CMake, Meson, and Make
- **Custom Tap Support**: Add, manage, and update third-party Homebrew taps for extended package availability
- **Lockfile Support**: Reproducible environments via `wax.lock` with pinned versions
- **Native Homebrew Compatibility**: Uses official formulae, bottles, and casks from Homebrew's JSON API
- **Homebrew Interoperability**: Works standalone or alongside Homebrew without conflicts - installation order independent
- **Modern Terminal UI**: Real-time progress bars, clean output, and responsive feedback
- **Minimal Resource Usage**: Single compiled binary with async I/O, no Ruby runtime overhead
- **Smart Caching**: Local formula index for offline search and instant lookups
- **Flexible Installation**: User-local (`~/.local/wax`) or system-wide deployment options
- **Built-in Self-Updater**: Update wax itself from crates.io (stable) or GitHub HEAD (nightly)
- **Windows Package Sources**: Scoop, winget, and Chocolatey integration via qualified names (`scoop/`, `winget/`, `choco/`) with portable installs to user-local paths

## Installation

### Linux and macOS

**One-liner (recommended)** — downloads the pre-built binary for your platform:

```bash
curl -fsSL https://raw.githubusercontent.com/plyght/wax/master/install.sh | bash
```

Installs to `~/.local/bin/wax`. Override the destination with `WAX_INSTALL_DIR=/usr/local/bin`.

On Linux, the installer and binary self-updater prefer static musl builds and fall back to glibc for older releases. For Bash, the installer adds Wax and its user package directories to `~/.bashrc`. Open a new terminal or run `source ~/.bashrc`. See [Linux setup](docs/LINUX_SUPPORT.md#bash-setup-without-homebrew) for bottle requirements.

**From a git clone** (builds with your Rust toolchain; no GitHub download):

```bash
git clone https://github.com/plyght/wax.git
cd wax
./install.sh
```

To **force** a pre-built release while standing in a clone, set `WAX_USE_RELEASE=1` before `./install.sh`.

### Windows

**One-liner (recommended)** — downloads the pre-built binary for your platform:

```powershell
irm https://raw.githubusercontent.com/plyght/wax/master/install.ps1 | iex
```

Installs to `%USERPROFILE%\.local\bin\wax.exe`. Override the destination with `$env:WAX_INSTALL_DIR = 'C:\Tools\bin'`.

**From a git clone** (builds with your Rust toolchain; no GitHub download):

```powershell
git clone https://github.com/plyght/wax.git
cd wax
.\install.ps1
```

To **force** a pre-built release while standing in a clone, set `$env:WAX_USE_RELEASE = '1'` before `.\install.ps1`.

### All platforms

GitHub Releases ship **Linux**, **macOS**, and **Windows** binaries (`wax-linux-*`, `wax-macos-*`, `wax-windows-x64.exe`, `wax-windows-arm64.exe`) with `.sha256` sidecars when published by CI.
The installer requires checksum verification by default. Set `WAX_NO_VERIFY=1` (or `$env:WAX_NO_VERIFY = '1'` on Windows) only when you explicitly accept installing without a `.sha256` sidecar.

**Homebrew tap:** `brew install undivisible/tap/wax`

**Cargo:**

```bash
cargo install waxpkg
```

**From source (manual)** — equivalent to `./install.sh` or `.\install.ps1` from a clone:

```bash
git clone https://github.com/plyght/wax.git
cd wax
cargo build --release
cp target/release/wax ~/.local/bin/
```

On Windows, copy `target\release\wax.exe` to a directory on your `PATH` (for example `%USERPROFILE%\.local\bin\`).

## Usage

```bash
# Update formula index
wax update

# Update wax itself
wax update s             # stable (from crates.io)
wax update self          # same as above
wax update -s            # same as above
wax update --self        # same as above
wax update sn            # nightly (from GitHub HEAD)
wax update self-nightly  # same as above
wax update -sn           # same as above
wax update -sf           # force reinstall stable
wax update sn --clean    # nightly + clean cargo git cache
wax update sn --no-clean # nightly + keep cargo cache
wax self-update          # stable self-update
wax self-update --nightly # nightly self-update from GitHub HEAD

# Search packages
wax search nginx
wax s nginx          # shorthand

# Show package details (auto-detects formulae or casks)
wax info nginx
wax info iterm2
wax show nginx       # alias

# List installed packages
wax list
wax ls               # shorthand

# Install packages (auto-detects formulae or casks)
wax install tree
wax install iterm2
wax i tree           # shorthand
wax install tree --user    # to ~/.local/wax
wax install tree --global  # to system directory
wax install tree --build-from-source  # force source build
wax install tree --no-script  # skip automatic post-install scripts

# Install casks with shorthand
wax cask iterm2
wax c firefox

# Manage custom taps (third-party taps must be trusted before install)
wax tap add user/repo --trust
wax tap list
wax tap trust user/repo
wax tap update user/repo
wax tap remove user/repo

# Uninstall packages (auto-detects formulae or casks)
wax uninstall tree
wax uninstall iterm2
wax rm tree          # shorthand

# Check for outdated packages
wax outdated

# Check installed formulae for known CVEs (Homebrew advisory database)
wax vulns                     # all installed formulae; exits 1 if any are open
wax vulns openssl@3 curl      # specific formulae
wax vulns --severity high     # only high/critical
wax vulns --json              # machine-readable, for CI
wax outdated --vulnerable     # which upgrades actually fix them
wax upgrade --vulnerable      # apply only those upgrades

# Upgrade packages (auto-detects formulae or casks)
wax upgrade              # upgrade all outdated packages
wax upgrade nginx        # upgrade specific package
wax upgrade nginx tree   # upgrade multiple packages
wax upgrade --self       # upgrade wax itself
wax upgrade -s -n        # nightly self-upgrade from GitHub HEAD
wax up -sn               # same as above
wax up nginx             # shorthand

# Generate lockfile
# Includes packages discovered from manual installs and other package managers when present
wax lock

# Install from lockfile
# Uses the same discovery pass to include manual installs / other package managers in the installed view
wax sync
```

### Windows package sources

On Windows, `wax install` and `wax search` accept **qualified package names** with an ecosystem prefix. Prefixes are case-insensitive. Use `brew/` or `homebrew/` to force the Homebrew formula index; omit a prefix to auto-pick the fastest matching source (Homebrew index, Scoop Main, winget-pkgs, or Chocolatey).

Supported prefixes: `scoop/`, `winget/`, `choco/`, `chocolatey/`, `brew/`, `homebrew/`.

```powershell
# Search a specific ecosystem
wax search scoop/ripgrep
wax search winget/Microsoft.WindowsTerminal
wax search choco/git

# Install from a specific ecosystem (portable layout under user-local paths)
wax install scoop/ripgrep
wax install winget/JesseDuffield.lazygit
wax install choco/git
wax install chocolatey/git   # alias for choco/

# Auto-pick the fastest matching source on Windows
wax install ripgrep

# Force Homebrew formula path (falls through to brew install flow)
wax install brew/openssl
wax install homebrew/openssl
```

Scoop and winget installs use portable zip/tar.gz layouts. Chocolatey support is limited to portable `tools/*.exe` packages (no MSI/system hooks). Packages with `/` in the id after a prefix are not supported.

## Configuration

Wax stores configuration and cache in `~/.wax/` (or platform-specific cache directory):

```
~/.wax/
  cache/
    formulae.json      # Cached formula index (~8,100 packages)
    casks.json         # Cached cask index (~7,500 apps)
  locks/
    wax.lock          # Lockfile for reproducible installs
  logs/
    wax.log           # Operation logs with structured tracing
```

### Lockfile Format

`wax.lock` uses TOML for human-readable version pinning:

```toml
[packages]
nginx = { version = "1.25.3", bottle = "arm64_ventura" }
openssl = { version = "3.1.4", bottle = "arm64_ventura" }
tree = { version = "2.1.1", bottle = "arm64_ventura" }
```



## Architecture

- `api.rs`: Homebrew JSON API client with async HTTP requests
- `cache.rs`: Local formula/cask index management and invalidation
- `bottle.rs`: Bottle download, extraction, and verification (SHA256 checksums)
- `builder.rs`: Source compilation with multi-build-system support (Autotools, CMake, Meson, Make)
- `cask.rs`: Cask handling for GUI applications (DMG mounting, app bundle copying)
- `deps.rs`: Dependency resolution with topological sorting
- `formula_parser.rs`: Ruby formula parsing and build metadata extraction
- `install.rs`: Installation orchestration (download → extract → symlink → hooks)
- `lockfile.rs`: Lockfile generation and synchronization
- `tap.rs`: Custom tap management (add, remove, update, formula loading)
- `commands/`: CLI command implementations (search, install, upgrade, tap, etc.)
- `ui.rs`: Terminal UI components using indicatif for progress tracking
- `error.rs`: Typed error handling with thiserror
- `package_spec.rs`: Qualified package name parsing (`scoop/`, `winget/`, `choco/`, `brew/`)
- `ecosystem_install.rs`: Routes installs to Homebrew, Scoop, winget, or Chocolatey on Windows
- `main.rs`: CLI parsing with clap and logging initialization

### Key Design Decisions

**JSON API over Git**: Fetches all ~15,600 formulae/casks via single HTTP request rather than cloning entire tap repository. Enables instant search without filesystem traversal.

**Bottles First, Source When Needed**: Prioritizes precompiled bottles for speed but automatically falls back to source compilation when bottles are unavailable. Supports multiple build systems for broad compatibility.

**Post-Install Control**: Runs supported post-install hooks when available through an installed Homebrew-compatible toolchain. Use `--no-script` on install/cask commands to skip automatic post-install work.

**Custom Tap Support**: Clones third-party taps as Git repositories, parses Ruby formula files, and integrates them with core formulae for unified package management.

**Async-First**: Uses the tokio multi-thread runtime for concurrent async I/O—HTTP, cache reads, and parallel install orchestration—with configurable download concurrency (default 8 simultaneous).

**Homebrew Interoperability**: Designed to coexist peacefully with Homebrew. Installs to the same Cellar structure using architecture-appropriate standard paths (`/opt/homebrew` on Apple Silicon, `/usr/local` on Intel). Detects and respects existing Homebrew installations, allowing both package managers to operate independently or simultaneously without conflicts. Installation order does not matter - wax functions identically whether installed before or after Homebrew.

## Development

```bash
# Build debug binary
cargo build

# Build optimized release
cargo build --release

# Run tests
cargo test

# Run with verbose logging
cargo run -- --verbose install tree

# Check for issues
cargo fmt --check
cargo clippy --all-targets --all-features --locked -- -D warnings
cargo test
cargo audit
```

Requires Rust 1.70+. Key dependencies:

- **CLI**: clap (parsing), console (colors), inquire (prompts)
- **Async**: tokio (multi-thread runtime, concurrent I/O), reqwest (HTTP), futures (combinators)
- **Serialization**: serde, serde_json, toml
- **UI**: indicatif (progress bars)
- **Compression**: tar, flate2 (gzip), sha2 (checksums)
- **Error Handling**: thiserror
- **Logging**: tracing, tracing-subscriber
- **Build Support**: num_cpus (parallel builds), tempfile (build directories)

## Performance

### Fresh installs, including downloads

Wax `0.20.35` installed these packages **3.1× to 6.6× faster than Homebrew** on an Apple M5 Pro running macOS 27.0. Times are median wall-clock seconds (min–max) across five runs per tool, including downloads, verification, extraction and linking.

| Install | Homebrew (s) | Wax (s) | Speedup |
|---|---:|---:|---:|
| `hello` | 3.017 (2.892–3.190) | 0.969 (0.636–2.731) | 3.1× |
| `flac` with `libogg` | 6.696 (5.495–8.724) | 1.404 (1.224–2.046) | 4.8× |
| `duf dust hyperfine` together | 5.213 (4.708–5.747) | 0.784 (0.710–1.254) | 6.6× |

We alternated tool order with populated catalogs and empty bottle caches. Wax used `--user`. Homebrew `7.0.14-78-g2595f4b` ran from an isolated, nonstandard prefix with auto-update and cleanup disabled. We checked the bottle hashes and installed versions, ran the linked programs, then removed the test packages between runs. Network conditions and prefix location can affect these results.

### Cached installs and removals

Each cached install started with the packages removed and the downloaded archives retained. Wax verified each archive again before extraction. These medians exclude checks that only reported “already installed.”

| Operation | Homebrew (ms) | Wax (ms) |
|---|---:|---:|
| Install `hello` from cache | 1,755 | 51 |
| Install `flac` and `libogg` from cache | 5,816 | 489 |
| Install `duf dust hyperfine` from cache | 3,675 | 79 |
| Uninstall `hello` | 398 | 28 |
| Uninstall `duf dust hyperfine` | 442 | 39 |

Use `WAX_PROFILE=1` with `wax install` or `wax uninstall` to see [stage timings](docs/CLI.md#install). Concurrent downloads overlap, so their durations do not add up to elapsed time.

### Warm-cache queries

Wax returned these three warm-cache queries **22.3× to 42.3× faster than Homebrew** on an Apple M5 Pro running macOS 27.0. Times include process startup and output. Each cell shows the median and the full range in milliseconds.

| Command | Homebrew (ms) | Wax (ms) | Speedup |
|---|---:|---:|---:|
| `search nginx` | 601 (466–1,008) | 27 (18–37) | 22.3× |
| `info nginx` | 507 (459–702) | 12 (10–15) | 42.3× |
| `deps --tree nginx` | 425 (415–443) | 12 (12–13) | 35.4× |

We ran Homebrew `7.0.14-78-g2595f4b` and Wax `0.20.34` (release build) nine times each, alternating order after one warmup. Network access was blocked during measurement. Both found nginx, reported version 1.31.11 and listed the same dependencies. Wax also searches descriptions, while Homebrew prints more detail for `info`. These timings exclude the first query that builds Wax’s compact index, installs and updates.

To compare the tools with populated caches, run:

```sh
cargo build --release --locked
bash benchmark.sh --queries-only --runs 9 --wax ./target/release/wax
```

Run `WAX_PROFILE=1 ./target/release/wax search nginx` separately to see [per-stage timings](docs/CLI.md#options) for catalog loading, tap indexes, matching and cleanup.

The [comparison script](benchmark.sh) checks results and disables Homebrew analytics and auto-updates. For older install and update measurements, see [historical comparisons](docs/comparison.md). To compare two Wax builds, use [benchmark-local.py](benchmark-local.py).

## Limitations

- **Linux Bottles**: Linux bottles require `patchelf` for ELF binary relocation. Install it first: `wax install patchelf`
- **Linux GUI / cask flow**: On Linux, GUI-style installs use cask Ruby metadata when an `on_linux` block is present; otherwise Wax may try snap, flatpak, or the native system package manager—not the macOS DMG install path.
- **macOS casks / DMG flow**: Full cask install, uninstall, and upgrade (DMG mounting, app bundle copying) is macOS-specific. Windows GUI apps are installed via portable Scoop/winget/Chocolatey packages, not the cask pipeline.
- **Windows package scope**: Scoop/winget/Chocolatey support covers portable installs only—no MSI installers, Chocolatey PowerShell hooks, or winget `winget.exe` delegation. Chocolatey packages must ship portable `tools/*.exe` binaries.
- **Build System Detection**: Source builds use heuristic detection of build systems. Complex or non-standard build configurations may fail.
- **Formula DSL Subset**: Parses essential Ruby formula syntax. Advanced features (conditional deps, patches, custom install blocks) may not be fully supported.
- **Platform maturity**: macOS is the primary development target. Linux support is functional but less tested. Windows is supported via Scoop, winget-pkgs, and Chocolatey portable installs alongside the Homebrew formula index.
- **Post-Install Coverage**: Wax can run supported post-install hooks when a compatible `brew postinstall` command is installed. Use `--no-script` to skip this behavior. Native post-install execution without Homebrew compatibility tooling is still limited.

## Acknowledgments

Huge thanks to [@undivisible](https://github.com/undivisible) on GitHub for being a massive help and contributor to this project. Wax wouldn't be what it is without his support. <br>
[@undivisible](https://github.com/undivisible): Huge thanks to [@plyght](https://github.com/plyght) for making the original base and contributing with all our projects together. Keep an eye on our org! We are going to make great things together!

## License

MIT License
