# Changelog

All notable changes to `ZeroVDD` (`zerovdd`) are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.1.5] - 2026-12-01

### Added
- Emit a bounded `%SystemRoot%\INF\setupapi.dev.log` delta/tail diagnostic excerpt to `stderr` whenever `DiInstallDriverW` fails so MSI logs (`WixQuietExec`) and CLI runs surface Windows SetupAPI policy and signature verification details directly.

## [0.1.4] - 2026-11-30

### Fixed
- Removed `CERT_STORE_OPEN_EXISTING_FLAG` when opening LocalMachine certificate stores for write (and handled `ERROR_FILE_NOT_FOUND` cleanly in read-only lookups and uninstall cleanup) so `--trust-verified-publisher` succeeds on fresh Windows 11 images where `LocalMachine\TrustedPublisher` has never been initialized in the registry yet.
- Switched MSI driver custom actions to WiX v5 `WixQuietExec` (`WixToolset.Util.wixext`, native `x64` and `ARM64`) so console windows never flash during install and any `zerovdd setup` output/stderr is captured verbatim in MSI logs.

## [0.1.3] - 2026-11-30

### Fixed
- Enabled static MSVC CRT linking (`-C target-feature=+crt-static`) for `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` in `.cargo/config.toml` (matching `driver-wdk/.cargo/config.toml`) and added a release-pipeline `dumpbin /dependents` guard so `zerovdd.exe`, `zerovdd-svc.exe`, and `zerovdd-tray.exe` have zero `VCRUNTIME140.dll` dependency and install cleanly on fresh Windows 11 systems without Visual C++ Redistributable.

## [0.1.2] - 2026-11-30

### Fixed
- Added `--trust-verified-publisher` to `zerovdd setup install` / `upgrade` (wired into MSI retail custom actions) so unattended `/qn` and WinGet installations verify `zerovdd.cat` + `zerovdd.dll` via `WinVerifyTrust` against built-in OS Root CAs and import only the leaf signer cert into `LocalMachine\TrustedPublisher` (never `LocalMachine\Root`), eliminating modal `0xE0000242` driver prompts and cleaning up the tracked entry on uninstall.

## [0.1.1] - 2026-11-30

### Added
- Windows 11 UMDF 2 / IddCx 1.10 Virtual Display Driver (`zerovdd.dll`, Universal `DIRID 13` `zerovdd.inf`, `x64` & `ARM64`), WDF Control Device interface (`\ZeroVddControl` gated to `SYSTEM` + `Administrators`), re-entrancy-safe `Pending -> Active` monitor registry, device-scoped D3D11 + zero-polling MMCSS swapchain workers, unnamed hardware cursor handler, and ETW TraceLogging (`ZeroVdd.Driver`).
- `zerovdd-edid` and `zerovdd-modes` (`#![no_std]`): EDID 1.4 + CTA-861-G synthesizer, custom EDID validation (`128..=512` bytes), explicit `--color-space` (`bt709`, `bt2020`, `dci-p3`), `--bpc` (`8`, `10`, `12` bpc), configurable `--ppi` (`48..=600`), per-display HDR10 mastering luminance overrides (`--max-nits`, `--max-fall`, `--min-nits-10k`), and 64-bit VESA CVT-RBv2 mode planning (up to 8K@240Hz and fractional 59.94/119.88/239.76 Hz).
- Managed Session-0 Windows service (`zerovdd-svc.exe`) with local-user ACL'd named pipe (`\\.\pipe\zerovdd-svc`, `SY`/`BA`/`IU`/`BU` + `PIPE_REJECT_REMOTE_CLIENTS`), active console-session CCD trampoline (supporting logged-in desktop, UAC, Lock Screen `Win+L`, Windows 11 CCD ghost-path filtering, and reboot recovery), persistent display reconciliation, default-on dynamic PnP `headless_standby` (4 s attach / 500 ms depart debounce, suspend safety, and TDR self-healing), and `sunshine.exe` crash supervision.
- Full CLI (`zerovdd.exe`): `setup` (SetupAPI/`newdev` Staging + pinned dev-cert helper), `display` (`add`, `remove`, `list`, `set-mode`, `switch-gpu`, `restore`, `--orientation`, `--position`, `--primary`, `--edid`), `edid inspect`, `sunshine` (`start`, `stop`, `status`, `configure` with `--no-headless-standby`), and `doctor` (`--json`, `--capture-etw`, with non-elevated IPC fallback for active display listing).
- Native Win32 system tray companion (`zerovdd-tray.exe`) with single-instance mutex, `TaskbarCreated` recovery, lazy menu snapshots, quick-add presets, per-display HDR/resolution switching, GPU switching, Sunshine status/stop/configure, physical display restore, `config.toml` opener, doctor JSON clipboard export, and Windows startup toggle.
- WiX v5 MSI installer (`installer/zerovdd.wxs`), three-stage Authenticode release pipeline (`.github/workflows/release.yml` supporting Azure Artifact Signing OIDC, SignPath Foundation, and PFX fallback) with Partner Center attestation CAB + CycloneDX SBOM generation, WinGet (`ZeroVDD.ZeroVDD`) templates, and Scoop (`zerovdd.json`) manifest.
