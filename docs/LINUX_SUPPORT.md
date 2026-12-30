# Linux Support

## Overview
wax now supports Linux alongside macOS. Core functionality (formula installation) works on both platforms, while macOS-specific features (casks) are properly guarded.

## Platform Detection

### Bottle Platform Detection
- **macOS**: `arm64_sonoma`, `sonoma`, `arm64_ventura`, `ventura`, etc. (based on OS version)
- **Linux**: `x86_64_linux`, `aarch64_linux`

### Homebrew Prefix Detection
The system automatically detects the Homebrew installation location:

**macOS**:
- ARM64: `/opt/homebrew` (default)
- x86_64: `/usr/local` (default)
- Falls back to `brew --prefix` command

**Linux**:
- Linuxbrew: `/home/linuxbrew/.linuxbrew` (default)
- Falls back to `/usr/local` or `brew --prefix` command

### Bash setup without Homebrew

The Linux installer prefers a static musl build of Wax that runs on both Alpine and glibc distributions. Older releases may have only a glibc build. Wax checks the downloaded binary before replacing your installation.

For Bash, the installer adds the install directory, `~/.local/wax/bin`, and `~/.local/wax/sbin` to `~/.bashrc`. `wax install` and `wax link` also add missing package paths when `$SHELL` is Bash. Open a new terminal or run `source ~/.bashrc`. If you manage `.bashrc` through a symlink, Wax leaves it alone. For manual setup with the default directories, use:

```bash
export PATH="$HOME/.local/bin:$HOME/.local/wax/bin:$HOME/.local/wax/sbin:$PATH"
```

To relocate Linux bottles, install `patchelf` with your distribution's package manager. Wax selects the loader for the package's own libc. Most Homebrew bottles require glibc, even when Wax itself runs on musl. A glibc bottle needs a compatible runtime in the prefix or on the host. Some require a newer glibc than your distribution provides.

If `command -v tree` finds the program but Bash reports “cannot execute: required file not found”, run `wax reinstall tree` with the updated Wax. `wax link tree` only recreates links.

## Linux services

`wax services` lists systemd unit files. Use `start`, `stop`, `restart`, or `status` with a service name. Start also enables automatic startup, and stop disables it. Wax uses the user manager by default and looks for `sh.brew.<name>.service` in installed packages. Use `--system` for registered system services or `--user` to explicitly select the user manager.

On Bazzite with the distribution's Tailscale installed, `wax services start tailscale` selects the system `tailscaled.service`. If authorization is required, use `sudo wax services start tailscale`. Check it with `wax services status tailscale`. Wax never registers a user-writable bottle as a root service. A Homebrew bottle alone does not supply the distribution's system unit.

## Cross-Platform Directories

Uses the `directories` crate for platform-appropriate paths:

**macOS**:
- Cache: `~/Library/Caches/wax`
- Data: `~/Library/Application Support/wax`
- Logs: `~/Library/Caches/wax/logs`

**Linux**:
- Cache: `~/.cache/wax`
- Data: `~/.local/share/wax`
- Logs: `~/.cache/wax/logs`

Fallback to `~/.wax` if directories cannot be determined.

## Platform-Specific Features

### Casks (macOS Only)
Cask operations are restricted to macOS:
- DMG mounting (`hdiutil`)
- PKG installation
- `/Applications` directory
- App bundle management

On Linux, attempting cask operations returns:
```
Error: Operation not supported on this platform: Cask installation is only supported on macOS. Use formulae for Linux packages.
```

### Formulae (Cross-Platform)
Core formula installation works on both platforms:
- Bottle download and extraction
- Symlink creation (`/usr/local/bin`, `/opt/homebrew/bin`, or `/home/linuxbrew/.linuxbrew/bin`)
- Dependency resolution
- Package state tracking

## Implementation Details

### Modified Files
1. **src/error.rs**: Added `PlatformNotSupported` error variant
2. **src/bottle.rs**: 
   - Extended `detect_platform()` for Linux
   - Updated `homebrew_prefix()` for Linuxbrew
   - Added macOS-specific guards to `macos_version()`
3. **src/cask.rs**:
   - Added `check_platform_support()` guard
   - Added `applications_dir()` helper
   - Guarded DMG/PKG/ZIP installation methods
4. **src/cache.rs**, **src/install.rs**: Use `directories` crate for cross-platform paths
5. **src/main.rs**: Cross-platform log directory detection
6. **src/commands/list.rs**: Enhanced Homebrew prefix detection
7. **src/commands/uninstall.rs**: Guarded cask uninstallation

### Platform Conditionals
Uses Rust's `cfg!` and `#[cfg(...)]` for compile-time platform detection:
- `#[cfg(target_os = "macos")]` - macOS-specific code
- `#[cfg(not(target_os = "macos"))]` - Non-macOS fallback
- `std::env::consts::OS` - Runtime OS detection ("macos", "linux")
- `std::env::consts::ARCH` - Runtime architecture ("x86_64", "aarch64")

## Testing

### Compilation Test
```bash
# Test macOS build (default)
cargo build --release

# Test Linux build (cross-compilation or on Linux)
cargo check --target x86_64-unknown-linux-gnu
cargo check --target aarch64-unknown-linux-gnu
```

### Runtime Testing
1. **Linux**: Install `patchelf` and configure your shell as above
2. Test formula installation: `wax install wget`
3. Verify error on cask attempt: `wax install --cask firefox` (should fail gracefully)
4. Check platform detection: Look for correct bottle platform in logs

## Known Limitations

### Linux
- Casks are not supported (macOS GUI apps)
- Some formulae may not have Linux bottles available
- System dependencies may differ from macOS

### Both Platforms
- Unix-only (Windows not supported - symlinks are Unix-specific)

## Future Enhancements
- Add Linux-specific package formats (AppImage, Flatpak) if casks are requested on Linux
- Improve error messages when bottles aren't available for Linux
- Add platform-specific configuration options
- Support for custom Homebrew installation paths
