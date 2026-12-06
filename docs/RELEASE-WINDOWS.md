# Windows0.6.0 packaging contract

Release tag: `v0.6.0-alpha.1` (prerelease). Cargo/application/installer version:
`0.6.0`. Final assets: `Volna-Setup-0.6.0-windows-x64.exe`,
`Volna-0.6.0-windows-x64.zip`, `SHA256SUMS.txt`. Neither binary is signed.
Publication is the coordinator's explicit final action; packaging does not publish.

## Trusted inputs and commands

Use the reviewed Rust1.92.0 GNU toolchain, MinGW-w64/GCC/binutils, an existing Cargo
cache and Python3.11+. Do not install tools from an arbitrary script. GNU resources
need `windres.exe`; PE import inspection needs `objdump.exe`. Keep target/output
paths ASCII; project sources may use Unicode. Builds are sequential, no shared
target directory with a parallel Cargo build. Normal pinned Cargo/native build
scripts execute as part of compilation; license assembly executes no dependency code.

```powershell
$env:CARGO_TARGET_DIR = 'D:\VolnaRustBuild\target'
.\scripts\build_release.ps1 -Python '<trusted-python.exe>' `
  -CargoHome 'D:\SocialLeadRustBuild' `
  -RustRoot 'D:\SocialLeadRustBuild\toolchain' `
  -MingwBin 'D:\SocialLeadRustBuild\mingw\mingw64\bin' `
  -Output 'D:\VolnaRelease-<fresh-id>'
```

The script runs application and setup unit tests, builds the application, obtains
the Windows normal/build dependency tree with installer feature, collects complete
license texts/checksums, prepares a portable ZIP and generated immutable Rust
`include_bytes!` payload, builds setup, then verifies setup imports and output hashes.
It uses `--locked --offline`: cache completeness must be resolved separately, without
changing dependency versions silently. `-SkipTests` is only for a coordinator who
already recorded the exact frozen-source tests; it does not mark them passed.

Individual setup compile:

```powershell
$env:VOLNA_SETUP_PAYLOAD_RS = 'D:\VolnaRelease-<id>\package\setup_payload.rs'
cargo build --release --locked --offline --features installer --bin volna-setup
```

Without this generated payload the setup binary compiles for unit checks, but
installation explicitly fails. Never distribute that empty check binary. The
payload consists only of fixed flat files: `volna.exe`, the exact Microsoft SDK x64 `WebView2Loader.dll`, user documentation, license
index/full notices/covered source archive and SHA-256 list. Package assembly fails
for unrecognized non-system PE imports, rather than producing a broken one-file
installer or silently copying unlicensed runtime DLLs.

## Installation-state contract

Production target comes from `SHGetKnownFolderPath(LocalAppData)`:
`Programs\Volna`. No environment-derived fallback target and no elevation.
Installed files use `versions/<version>-<payload hash>-<setup hash>/...`; `install-state.json`
has bounded schema1, product identity, active/previous ID, at most16 owned versions,
exact flat filename allowlist and SHA-256 values. Including setup hash permits an
installer-only fix with the same application payload to be installed safely.

All existing ancestors/managed paths reject reparse points. Manifest activation
uses a flushed temporary file and `MoveFileExW(REPLACE_EXISTING|WRITE_THROUGH)`.
Version bytes are complete/hash-verified before activation. Old directories remain;
no background pruning or recursive delete. Interrupted staging may remain and is
reported, not blindly overwritten. These path checks do not claim to defeat a
malicious process racing filesystem changes under the same Windows account.

Native COM shortcuts are explicit Start-menu/Desktop options; HKCU registers only
this product's uninstall key. Installer never changes autostart, services, firewall,
protocol/file associations or system/browser defaults. Uninstall deletes exact
hash-owned files and empty directories only; profile is outside the installation
tree. Modified/unknown files remain. Temporary uninstall helper remains in TEMP.
Rollback switches executable versions, not schema/history; closed-profile backup
is necessary before an update with potential future migration.

## Isolated acceptance

Root must execute against a fresh path with the exact basename shown below:

```powershell
$testRoot = 'D:\VolnaInstallTests\Volna-Installer-Test-<UUID>'
& '<final-setup.exe>' --install --test-root $testRoot --no-shortcuts
& '<final-setup.exe>' --install --test-root $testRoot --no-shortcuts
# Update with a distinct reviewed fixture payload/helper, then:
& '<final-setup.exe>' --rollback --test-root $testRoot
& '<final-setup.exe>' --uninstall --test-root $testRoot
```

Test-root mode disables registry/shortcuts and never uses the real profile. It may
only create a new empty directory or reopen this installer's checked manifest.
Add owned test sentinels as unknown/modified files and assert they remain after
uninstall; preserve a separate profile sentinel. Verify manifest traversal, unknown
product, reparse ancestors, changed EXE, running-app failure, install/reinstall,
distinct-version activation/previous/rollback and the pinned WebView2 loader requirement. Do not delete
test artifacts recursively without separately checking resolved absolute targets.

Actual production KnownFolder/HKCU/COM start-menu/desktop behavior, unsigned launch
on a second Windows machine, physical media devices and a friend's NAT path are
separate gates. The isolated test does not prove them. Record the exact final
setup/app hashes, OS/toolchain, methods and outcomes before public distribution.

`.github/workflows/release.yml` is an explicit manual, owner-provisioned GNU runner
workflow. It performs no automatic tool installation, account setup, signing or
publication. Configure the four `VOLNA_RELEASE_*` repository variables with trusted
local paths if this workflow is adopted; no such runner is claimed to exist.

The x64 loader SHA-256 is `86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5` (Microsoft WebView2 SDK1.0.3800.47). stage_webview2_loader.ps1 verifies exact bytes and Microsoft Authenticode. Both SDK LICENSE and NOTICE are preserved. WebView2 Runtime itself is not bundled or installed automatically.
