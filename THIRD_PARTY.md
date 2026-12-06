# Third-party components

The original-project license is not specified; see [LICENSE](LICENSE). Dependencies
retain their own terms. The Windows package includes:

- `THIRD_PARTY_COMPONENTS.json`: exact versions, declared license expressions,
  Cargo archive SHA-256 values, source repositories, notice file hashes and scope.
- `THIRD_PARTY_NOTICES.txt`: full collected license/copyright/NOTICE texts,
  including bundled fonts, native dependencies and Rust/GNU runtime notices.
- `THIRD_PARTY_SOURCES.zip`: unmodified published source archives for the explicitly
  marked standard-MIT-text fallback, and covered MPL sources if present in the
  supplied target tree; their checksums appear in the component index. The current
  Windows target tree contains no MPL component (attohttpc is lock-only).

The component list comes from the exact Windows GNU Cargo target tree with
normal/build edges and the installer feature. It conservatively includes build
tools/features, not a byte-level symbol inventory. Other lock-only platform/dev
packages are listed separately, not asserted to be linked. The bundle generator
fails on a missing license text or changed crate checksum. Some published workspace
crates omit root license texts; pinned upstream texts are stored under
`installer/upstream-licenses`, with exact `.cargo_vcs_info` commit and source URL.
Some crates with an unambiguous MIT/MIT-alternative declaration have no available
component-specific LICENSE text. Their records explicitly say
`standardTermsFromDeclaredSpdx`: canonical SPDX MIT terms are supplied, exact
published manifest/authors/source notices are retained in the included `.crate`
archives, and no copyright owner/year is fabricated. This fallback is distinguished
from an exact upstream notice; it is not proof of legal compliance.
This source-based inventory is not a legal opinion or a complete dependency-security audit.

Principal components: eframe/egui0.33.3 (MIT OR Apache-2.0, with separate font terms),
libp2p0.56.0 (MIT), Iroh1.6.0 (MIT OR Apache-2.0), Tokio1.48.0 (MIT),
rusqlite0.37.0/SQLite (MIT/public-domain upstream SQLite), cpal0.16.0 (Apache-2.0),
axum0.8.6 (MIT), rfd0.15.4 (MIT), windows-rs0.62.2 (MIT OR Apache-2.0),
and the cryptographic crates pinned in `Cargo.lock`.

GNU builds use Rust1.92.0, MinGW-w6414.0.0(UCRT), and the existing WinLibs GCC16.2.0
toolchain. The package checks PE imports and fails on an unbundled non-system DLL;
the release is intended to contain no separate GNU runtime DLLs. Statically linked
runtime notices are still supplied: GCC GPLv3 plus Runtime Library Exception3.1,
MinGW-w64 runtime copyright/license texts and winpthreads notices. Text provenance
and hashes are recorded in `installer/runtime-notices/SOURCES.json`.
Windows system DLLs, Microsoft WebView2 Runtime and build tools themselves are not redistributed.

Calls use wry0.58.2 and webview2-com/sys0.39.1 to embed the installed WebView2 Runtime.
The x64 WebView2Loader.dll from Microsoft SDK1.0.3800.47 is redistributed under its
included SDK LICENSE/NOTICE; its pinned SHA-256 is listed in RELEASE-WINDOWS.md.
The Runtime is not downloaded or installed by Volna. Media HTML/CSS/JS and
the Volna icon are project assets, with no CDN/remote asset dependency. Native
linking does not turn the entire project into the license of one dependency.

Iroh1.6.0 source commit `9432590936f1bb9b7ad6d3933d5584c0da1478fd`, crate SHA-256
`b47ccc5094758ea037a2b87086a36f8f1964b64a0088b3e7e01533f290f7b6ad`.
Public discovery/relay use follows the external operator's availability and policy:
[N0 relays](https://docs.iroh.computer/iroh-services/relays/public).

Fluxer was examined as a functional reference; its server source, logos, artwork
and interface text were not copied. This is not a Fluxer fork or compatible client.
Development rules/templates are not evidence of product security.
