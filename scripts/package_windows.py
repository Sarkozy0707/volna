"""Offline Windows payload/portable ZIP assembly; execute no package code."""
from __future__ import annotations
import argparse
import hashlib
import json
import re
import shutil
import subprocess
import zipfile
import tomllib
from pathlib import Path
ROOT = Path(__file__).resolve().parents[1]
VERSION = tomllib.loads((ROOT / 'Cargo.toml').read_text('utf-8'))['package']['version']
LOADER_SHA256 = '86545b66cdb0603bc26b626fb9ad610cb6e71f28d468f5ea66df23b03dda96d5'
SYSTEM_DLLS = set('advapi32.dll bcrypt.dll bcryptprimitives.dll cfgmgr32.dll combase.dll comctl32.dll comdlg32.dll crypt32.dll d3d11.dll d3d12.dll dwmapi.dll dxgi.dll gdi32.dll imm32.dll iphlpapi.dll kernel32.dll msimg32.dll msvcrt.dll ncrypt.dll netapi32.dll normaliz.dll ntdll.dll ole32.dll oleaut32.dll opengl32.dll powrprof.dll propsys.dll psapi.dll rpcrt4.dll secur32.dll setupapi.dll shell32.dll shlwapi.dll ucrtbase.dll user32.dll userenv.dll usp10.dll uxtheme.dll version.dll winhttp.dll winmm.dll winspool.drv ws2_32.dll wtsapi32.dll'.split())
def sha(path: Path) -> str:
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()
def imports(path: Path, objdump: Path, bundled: frozenset[str] = frozenset()) -> list[str]:
    if not str(path).isascii():
        raise ValueError('Executable path must be ASCII for GNU objdump')
    result = subprocess.run([str(objdump), '-p', str(path)], capture_output=True, text=True, check=True)
    names = sorted(set(re.findall(r'DLL Name:\s*(\S+)', result.stdout)), key=str.lower)
    if not names:
        raise ValueError('No PE imports found')
    for name in names:
        lower = name.lower()
        if lower not in SYSTEM_DLLS and lower not in bundled and not re.fullmatch(r'(api|ext)-ms-win-[a-z0-9-]+\.dll', lower):
            raise ValueError(f'Unbundled/non-system DLL {name}; only the pinned WebView2 loader is admitted.')
    return names
def checksums(directory: Path) -> None:
    lines = [f'{sha(path)}  {path.name}' for path in sorted(directory.iterdir()) if path.is_file() and path.name != 'SHA256SUMS.txt']
    (directory / 'SHA256SUMS.txt').write_text('\n'.join(lines) + '\n', 'utf-8')
def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path)
    parser.add_argument('--licenses', type=Path)
    parser.add_argument('--webview2-loader', type=Path, help='Exact Microsoft SDK 1.0.3800.47 x64 loader')
    parser.add_argument('--out', required=True, type=Path)
    parser.add_argument('--objdump', required=True, type=Path)
    parser.add_argument('--setup', type=Path, help='Finalize an existing prepared output with a built setup')
    args = parser.parse_args()
    out = args.out.resolve(); objdump = args.objdump.resolve(strict=True)
    if args.setup:
        spec = json.loads((out / 'package-inputs.json').read_text('utf-8'))
        if spec['version'] != VERSION:
            raise ValueError('Package version mismatch')
        for item in spec['payload']:
            if sha(out / 'payload' / item['name']) != item['sha256']:
                raise ValueError(f'Payload changed after setup compilation: {item["name"]}')
        setup = args.setup.resolve(strict=True); dependencies = imports(setup, objdump)
        destination = out / f'Volna-Setup-{VERSION}-windows-x64.exe'
        if destination.exists():
            raise FileExistsError(destination)
        shutil.copyfile(setup, destination)
        spec['setup'] = {'sha256': sha(destination), 'imports': dependencies, 'file': destination.name, 'unsigned': True}
        (out / 'package-result.json').write_text(json.dumps(spec, indent=2) + '\n', 'utf-8')
        release_files = [destination, out / f'Volna-{VERSION}-windows-x64.zip']
        (out / 'SHA256SUMS.txt').write_text(''.join(f'{sha(p)}  {p.name}\n' for p in release_files), 'utf-8')
        print(json.dumps({'setup': str(destination), 'portable': str(release_files[1]), 'checksums': str(out / 'SHA256SUMS.txt')}))
        return
    if not args.exe or not args.licenses or not args.webview2_loader:
        raise ValueError('--exe, --licenses and --webview2-loader required')
    if out.exists():
        raise FileExistsError('Fresh output directory required; no recursive overwrite/cleanup')
    if not str(out).isascii():
        raise ValueError('Use ASCII output path for generated Rust include paths')
    loader = args.webview2_loader.resolve(strict=True)
    if sha(loader) != LOADER_SHA256:
        raise ValueError('WebView2 loader differs from the reviewed Microsoft SDK x64 binary')
    loader_imports = imports(loader, objdump)
    exe = args.exe.resolve(strict=True); dependencies = imports(exe, objdump, frozenset({'webview2loader.dll'}))
    payload = out / 'payload'; payload.mkdir(parents=True)
    shutil.copyfile(exe, payload / 'volna.exe')
    shutil.copyfile(loader, payload / 'WebView2Loader.dll')
    for source, name in [(ROOT / 'README.md', 'README.md'), (ROOT / 'LICENSE', 'LICENSE'), (ROOT / 'THIRD_PARTY.md', 'THIRD_PARTY.md'), (ROOT / 'docs' / 'INSTALL.md', 'INSTALL.md'), (ROOT / 'docs' / 'FRIEND-TEST.md', 'FRIEND-TEST.md')]:
        shutil.copyfile(source, payload / name)
    for name in ['THIRD_PARTY_NOTICES.txt', 'THIRD_PARTY_COMPONENTS.json', 'THIRD_PARTY_SOURCES.zip']:
        shutil.copyfile(args.licenses / name, payload / name)
    index = json.loads((payload / 'THIRD_PARTY_COMPONENTS.json').read_text('utf-8'))
    if index['cargoLockSha256'] != sha(ROOT / 'Cargo.lock'):
        raise ValueError('License index refers to another Cargo.lock')
    checksums(payload)
    items = [{'name': p.name, 'sha256': sha(p), 'bytes': p.stat().st_size} for p in sorted(payload.iterdir())]
    identity = hashlib.sha256(json.dumps(items, sort_keys=True).encode()).hexdigest()[:16]
    source = f'pub const PAYLOAD_ID: &str = "{identity}";\npub static PAYLOAD: &[PayloadFile] = &[\n'
    for item in items:
        source += f'    PayloadFile {{ name: {json.dumps(item["name"])}, sha256: {json.dumps(item["sha256"])}, bytes: include_bytes!({json.dumps(str(payload / item["name"]))}) }},\n'
    source += '];\n'
    (out / 'setup_payload.rs').write_text(source, 'utf-8')
    spec = {'version': VERSION, 'payloadId': identity, 'payload': items, 'appImports': dependencies, 'webview2Loader': {'sha256':LOADER_SHA256,'imports':loader_imports,'sdk':'1.0.3800.47','runtimeBundled':False}, 'cargoLockSha256': sha(ROOT / 'Cargo.lock'), 'setupSource': str(out / 'setup_payload.rs')}
    (out / 'package-inputs.json').write_text(json.dumps(spec, indent=2) + '\n', 'utf-8')
    with zipfile.ZipFile(out / f'Volna-{VERSION}-windows-x64.zip', 'x', compression=zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(payload.iterdir()):
            archive.write(path, f'Volna-{VERSION}/{path.name}')
    print(json.dumps({'payload': str(out / 'setup_payload.rs'), 'payloadId': identity, 'portable': str(out / f'Volna-{VERSION}-windows-x64.zip')}))
if __name__ == '__main__':
    main()
