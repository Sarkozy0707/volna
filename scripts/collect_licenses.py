"""Read exact Cargo cache sources and assemble an offline third-party bundle.

No package code is imported or executed. The target tree must be produced from
the frozen manifest by Cargo; a lock entry alone does not mean linked code.
"""
from __future__ import annotations
import argparse
import hashlib
import json
import re
import tomllib
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]

def sha(path: Path) -> str:
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()

def license_files(source: Path, package: dict) -> list[Path]:
    found = []
    for path in source.rglob('*'):
        if not path.is_file() or path.is_symlink():
            continue
        name = path.name.lower()
        if (re.search(r'^(licen[cs]e|copying|copyright|notice)([._-]|$)|[-_]licen[cs]e([._-]|$)', name)
                or name in {'ofl.txt', 'ufl.txt', 'hack-regular.txt'}):
            if path.stat().st_size <= 2 * 1024 * 1024:
                found.append(path)
    declared = package.get('license-file')
    if declared:
        path = (source / declared).resolve()
        if not path.is_relative_to(source.resolve()) or not path.is_file():
            raise ValueError(f'Unsafe/missing license-file in {source.name}')
        found.append(path)
    return sorted(set(found))

def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--tree', required=True, type=Path)
    parser.add_argument('--cargo-home', required=True, type=Path)
    parser.add_argument('--rust-root', required=True, type=Path)
    parser.add_argument('--output', required=True, type=Path)
    args = parser.parse_args()
    lock = tomllib.loads((ROOT / 'Cargo.lock').read_text('utf-8'))
    project = tomllib.loads((ROOT / 'Cargo.toml').read_text('utf-8'))['package']
    packages = {(p['name'], p['version']): p for p in lock['package'] if 'source' in p}
    tree = args.tree.read_text('utf-8-sig')
    included = set(re.findall(r'^([A-Za-z0-9_-]+) v([^\s]+)', tree, flags=re.M))
    included.discard((project['name'], project['version']))
    if not included or not included <= packages.keys():
        raise ValueError(f'Target tree does not match Cargo.lock: {included - packages.keys()}')
    output = args.output.resolve()
    output.mkdir(parents=True, exist_ok=True)
    for name in ['THIRD_PARTY_NOTICES.txt', 'THIRD_PARTY_COMPONENTS.json', 'THIRD_PARTY_SOURCES.zip']:
        if (output / name).exists():
            raise FileExistsError(f'Fresh output required: {name}')
    records, chunks, sources, missing = [], [], [], []
    upstream_root = ROOT / 'installer' / 'upstream-licenses'
    upstream_index = json.loads((upstream_root / 'index.json').read_text('utf-8')) if (upstream_root / 'index.json').exists() else {}
    cache_dirs = sorted((args.cargo_home / 'registry' / 'src').glob('*'))
    for key in sorted(included):
        item = packages[key]
        directory = next((base / f'{key[0]}-{key[1]}' for base in cache_dirs if (base / f'{key[0]}-{key[1]}').is_dir()), None)
        if directory is None:
            raise FileNotFoundError(f'Cargo source missing: {key}')
        archive = args.cargo_home / 'registry' / 'cache' / directory.parent.name / (directory.name + '.crate')
        if not archive.is_file() or sha(archive) != item['checksum']:
            raise ValueError(f'Cargo archive checksum mismatch: {key}')
        manifest = tomllib.loads((directory / 'Cargo.toml').read_text('utf-8'))['package']
        expression = manifest.get('license', '')
        files = license_files(directory, manifest)
        supplemental = upstream_index.get(directory.name, {}).get('files', [])
        normalized_license = re.sub(r'\s+', ' ', expression).strip()
        fallback = not files and not supplemental and normalized_license in {'MIT', 'MIT OR Apache-2.0', 'Apache-2.0 OR MIT', 'MIT/Apache-2.0'}
        if not expression or (not files and not supplemental and not fallback):
            missing.append(f'{directory.name}: license expression or actual text missing; no permitted unambiguous MIT fallback')
        record = {'name': key[0], 'version': key[1], 'license': expression, 'authors': manifest.get('authors', []), 'source': item['source'], 'crateSha256': item['checksum'], 'manifestSha256': sha(directory / 'Cargo.toml'), 'repository': manifest.get('repository'), 'noticeFiles': []}
        chunks.append(f'\n{"="*78}\n{directory.name}\nDeclared license: {expression}\nCrate SHA-256: {item["checksum"]}\nSource: {manifest.get("repository", item["source"])}\n')
        for path in files:
            try:
                text = path.read_text('utf-8', errors='strict')
            except UnicodeDecodeError as error:
                raise ValueError(f'Non-UTF8 notice needs explicit review: {path}') from error
            relative = path.relative_to(directory).as_posix()
            record['noticeFiles'].append({'path': relative, 'sha256': sha(path)})
            chunks.append(f'\n--- {relative} ---\n{text}\n')
        for notice in supplemental:
            path = upstream_root / notice['path']
            if not path.resolve().is_relative_to(upstream_root.resolve()) or sha(path) != notice['sha256']:
                raise ValueError('Supplemental license snapshot changed')
            record['noticeFiles'].append(notice)
            record['upstreamCommit'] = upstream_index[directory.name]['commit']
            record['crateVcsDirty'] = upstream_index[directory.name]['crateVcsDirty']
            chunks.append(f'\n--- Upstream text: {notice["url"]} ---\n{path.read_text("utf-8")}\n')
        if fallback:
            standard = ROOT / 'installer' / 'runtime-notices' / 'SPDX-MIT-standard.txt'
            if sha(standard) != 'b05785f9f18e6716bab63424b11454513b9943a222595b70411009202fc592b5':
                raise ValueError('Pinned SPDX MIT standard text changed')
            # Canonical terms are explicitly distinguished from a missing
            # component-specific copyright notice, never manufactured as one.
            record['standardTermsFromDeclaredSpdx'] = {
                'selectedLicense': 'MIT', 'upstreamLicenseTextAbsent': True,
                'standardSource': 'https://raw.githubusercontent.com/spdx/license-list-data/d46e94e2c78ceede1cfc63cfa0396472d2798d4c/text/MIT.txt',
                'standardTextSha256': sha(standard),
                'authorshipSource': 'unmodified published Cargo.toml authors and source archive; no copyright holder/year invented',
                'attemptedUpstreamCommit': upstream_index.get(directory.name, {}).get('commit'),
                'crateVcsDirty': upstream_index.get(directory.name, {}).get('crateVcsDirty')}
            chunks.append('\nNOTICE PROVENANCE: standardTermsFromDeclaredSpdx. The published crate declares the MIT license (possibly as an alternative); its component-specific LICENSE text was absent/unavailable. The following is the standard MIT template, not an invented component copyright notice. Exact original manifest/authors/source headers remain in the included unmodified Cargo source archive.\n')
            chunks.append('Published authors metadata: ' + json.dumps(manifest.get('authors', []), ensure_ascii=False) + '\n')
            chunks.append(standard.read_text('utf-8') + '\n')
            # Preserve every available source/copyright notice by shipping the
            # entire checksum-matched published source, with no extraction.
            sources.append(archive)
            record['includedSourceArchive'] = archive.name
        # Ship the unmodified covered source with MPL components, not only a
        # remote link. Cargo archives are data and are never extracted/executed.
        if 'MPL-' in expression:
            sources.append(archive)
            record['coveredSourceArchive'] = archive.name
        records.append(record)
    runtime = ROOT / 'installer' / 'runtime-notices'
    runtime_files = sorted(p for p in runtime.iterdir() if p.is_file())
    if len(runtime_files) < 4:
        missing.append('GNU/MinGW runtime notices are incomplete')
    rust_docs = args.rust_root / 'share' / 'doc' / 'rust'
    rust_files = [rust_docs / 'COPYRIGHT-library.html'] + sorted((rust_docs / 'licenses').glob('*.txt'))
    if not all(path.is_file() for path in rust_files) or len(rust_files) < 5:
        missing.append('Rust standard-library copyright/licenses missing')
    runtime_records = []
    for path in runtime_files + rust_files:
        chunks.append(f'\n{"="*78}\nRuntime / standard library: {path.name}\nSHA-256: {sha(path)}\n\n{path.read_text("utf-8")}\n')
        runtime_records.append({'name': path.name, 'sha256': sha(path)})
    if missing:
        raise ValueError('\n'.join(missing))
    index = {'schema': 1, 'scope': 'target Cargo tree normal+build dependencies with installer feature; conservative superset, not a byte-level linked-symbol inventory', 'target': 'x86_64-pc-windows-gnu', 'cargoLockSha256': sha(ROOT / 'Cargo.lock'), 'cargoTreeSha256': sha(args.tree), 'components': records, 'lockOnly': [{'name': k[0], 'version': k[1], 'reason': 'not in supplied Windows normal+build target tree'} for k in sorted(packages.keys() - included)], 'runtimeNotices': runtime_records}
    (output / 'THIRD_PARTY_COMPONENTS.json').write_text(json.dumps(index, ensure_ascii=False, indent=2) + '\n', 'utf-8')
    (output / 'THIRD_PARTY_NOTICES.txt').write_text('Volna ' + project['version'] + ' — third-party terms\nOriginal-project license is not specified. Third-party terms below remain applicable.\nThe component index describes scope; inclusion here does not mean a separate library binary is shipped.\n' + ''.join(chunks), 'utf-8')
    with zipfile.ZipFile(output / 'THIRD_PARTY_SOURCES.zip', 'x', compression=zipfile.ZIP_DEFLATED) as bundle:
        for archive in sources:
            bundle.write(archive, archive.name)
        bundle.writestr('README.txt', 'Unmodified MPL covered-source archives plus original published sources for components using the explicitly marked standard MIT terms fallback. All are matched by SHA-256 in THIRD_PARTY_COMPONENTS.json. .crate is a gzip-compressed tar archive. Their original manifest/authors/source notices are retained, and third-party rights are unchanged. No package code was executed for assembly.\n')
    print(json.dumps({'components': len(records), 'lockOnly': len(index['lockOnly']), 'coveredSourceArchives': [p.name for p in sources], 'output': str(output)}))

if __name__ == '__main__':
    main()
