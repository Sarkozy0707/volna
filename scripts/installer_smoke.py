"""Owned isolated Windows installer acceptance. No recursive cleanup or registry.

Run only after source review, on the exact locally-built setup/spec pair. This
script never opens a personal profile or media device. All artifacts are retained.
"""
from __future__ import annotations
import argparse, hashlib, json, os, subprocess, sys, time, uuid
from pathlib import Path
ROOT = Path(__file__).resolve().parents[1]

def sha(path):
    with Path(path).open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()

def state(root):
    path = root / 'install-state.json'
    assert path.stat().st_size <= 128*1024
    result = json.loads(path.read_text('utf-8'))
    assert result['product'] == 'Sarkozy0707.Volna.Alpha' and result['schema'] == 1
    return result

def expected(setup, spec):
    return f'{spec["version"]}-{spec["payloadId"]}-{sha(setup)[:16]}'

def verify(root, setup, spec):
    value = state(root); active = expected(setup, spec)
    assert value['active'] == active, ('active ID mismatch', value['active'], active)
    version = next(v for v in value['versions'] if v['id'] == active)
    wanted = {p['name']: p['sha256'] for p in spec['payload']}
    wanted['volna-setup.exe'] = sha(setup)
    assert {p['name']: p['sha256'] for p in version['files']} == wanted
    for name, digest in wanted.items():
        assert Path(name).name == name and '/' not in name and '\\' not in name
        assert sha(root / 'versions' / active / name) == digest, name
    return value

def main():
    p = argparse.ArgumentParser(description=__doc__)
    p.add_argument('--setup', required=True, type=Path)
    p.add_argument('--spec', required=True, type=Path)
    p.add_argument('--alternate-setup', type=Path)
    p.add_argument('--alternate-spec', type=Path)
    p.add_argument('--output', type=Path)
    a = p.parse_args()
    if sys.platform != 'win32': raise ValueError('Windows-only acceptance')
    if bool(a.alternate_setup) != bool(a.alternate_spec): raise ValueError('Alternate setup and spec must be supplied together')
    setup = a.setup.resolve(strict=True); spec = json.loads(a.spec.read_text('utf-8'))
    alternate = a.alternate_setup.resolve(strict=True) if a.alternate_setup else None
    alternate_spec = json.loads(a.alternate_spec.read_text('utf-8')) if alternate else None
    out = (a.output or ROOT / 'artifacts' / ('installer-smoke-' + str(uuid.uuid4()))).resolve()
    if out.exists(): raise FileExistsError('Fresh output required')
    out.mkdir(parents=True)
    root = out / ('Volna-Installer-Test-' + str(uuid.uuid4()))
    profile = out / 'isolated-profile'; profile.mkdir()
    profile_sentinel = profile / 'must-survive.txt'; profile_sentinel.write_text('owned isolated profile sentinel', 'utf-8')
    result = {'status': 'RUNNING', 'setupSha256': sha(setup), 'specSha256': sha(a.spec), 'checks': {}, 'noPersonalProfile': True, 'artifactsRetained': True}
    process = None
    def run(action, selected=setup, selected_root=root, success=True):
        command = [str(selected), action, '--test-root', str(selected_root), '--no-shortcuts']
        completed = subprocess.run(command, capture_output=True, text=True, encoding='utf-8', errors='replace', timeout=60, creationflags=subprocess.CREATE_NO_WINDOW)
        # Outputs are local-only diagnostics. Never invoke a shell or kill by name.
        if (completed.returncode == 0) != success:
            raise AssertionError(f'{action}: exit {completed.returncode}; stderr={completed.stderr[:1200]}')
        return completed
    def close_owned():
        nonlocal process
        if process is not None:
            if process.poll() is None:
                try: process.stdin.write('{"op":"quit"}\n'); process.stdin.flush()
                except (BrokenPipeError, OSError): pass
                try: process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    process.terminate()
                    try: process.wait(timeout=5)
                    except subprocess.TimeoutExpired: process.kill(); process.wait(timeout=5)
            process.stdin.close(); process = None
    try:
        run('--install'); first = verify(root, setup, spec)
        result['checks']['installExactPayloadAndHelper'] = 'PASS'
        run('--install'); repeated = verify(root, setup, spec)
        assert repeated == first
        result['checks']['repeatInstallIdempotent'] = 'PASS'
        # Reject malformed ownership paths before any deletion; restore only our
        # own test manifest. Real installer state/user files are never opened.
        manifest_path = root / 'install-state.json'; original = manifest_path.read_bytes()
        tampered = json.loads(original); tampered['versions'][0]['files'][0]['name'] = '..\\isolated-profile\\must-survive.txt'
        manifest_path.write_text(json.dumps(tampered), 'utf-8')
        try:
            run('--uninstall', success=False)
            assert profile_sentinel.read_text('utf-8') == 'owned isolated profile sentinel'
            assert (root / 'versions' / first['active'] / 'volna.exe').exists()
        finally:
            manifest_path.write_bytes(original)
        result['checks']['manifestTraversalRejectedWithoutDelete'] = 'PASS'
        app = root / 'versions' / first['active'] / 'volna.exe'
        process = subprocess.Popen([str(app), '--headless', '--script', '--auto-network', 'off', '--no-mdns', '--data-dir', str(profile)], stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, text=True, encoding='utf-8', creationflags=subprocess.CREATE_NO_WINDOW)
        time.sleep(1)
        assert process.poll() is None, 'Owned offline headless app exited unexpectedly'
        before = manifest_path.read_bytes()
        run('--install', success=False)
        assert manifest_path.read_bytes() == before
        close_owned()
        result['checks']['runningOwnedApplicationBlocksUpdate'] = 'PASS'
        if alternate:
            assert expected(alternate, alternate_spec) != first['active'], 'Alternate fixture must be a distinct payload/helper'
            run('--install', selected=alternate); updated = verify(root, alternate, alternate_spec)
            assert updated['previous'] == first['active'] and len(updated['versions']) == 2
            run('--rollback', selected=alternate); rolled = verify(root, setup, spec)
            assert rolled['previous'] == updated['active']
            result['alternateSetupSha256'] = sha(alternate)
            result['alternateSpecSha256'] = sha(a.alternate_spec)
            result['checks']['distinctUpdateAndRollback'] = 'PASS'
        else:
            result['checks']['distinctUpdateAndRollback'] = 'NOT_RUN: alternate fixture not supplied'
        # Attempt an unprivileged directory symlink only. No elevation, mklink,
        # junction tools, shell invocation or recursive cleanup.
        victim = out / 'reparse-victim'; victim.mkdir()
        sentinel = victim / 'must-survive.txt'; sentinel.write_text('outside target', 'utf-8')
        link = out / ('Volna-Installer-Test-' + str(uuid.uuid4()))
        try: os.symlink(victim, link, target_is_directory=True)
        except OSError as error:
            result['checks']['reparseRejected'] = f'NOT_RUN: symlink creation unavailable (winerror {error.winerror})'
        else:
            run('--install', selected_root=link, success=False)
            assert sentinel.read_text('utf-8') == 'outside target' and list(victim.iterdir()) == [sentinel]
            result['checks']['reparseRejected'] = 'PASS'
        final = state(root)
        changed = root / 'versions' / final['active'] / 'README.md'
        changed.write_bytes(changed.read_bytes() + b'\nowned modified-file sentinel\n')
        changed_hash = sha(changed)
        unknown = root / 'unknown-owned-test-sentinel.txt'; unknown.write_text('preserve unknown', 'utf-8')
        # A newer manager must interpret all retained payload filenames after
        # rollback; an older helper may not know newly introduced runtime DLLs.
        management_setup = alternate or setup
        run('--uninstall', selected=management_setup)
        result['uninstallManagerSha256'] = sha(management_setup)
        assert not manifest_path.exists()
        assert sha(changed) == changed_hash and unknown.read_text('utf-8') == 'preserve unknown'
        assert profile_sentinel.read_text('utf-8') == 'owned isolated profile sentinel'
        for version in final['versions']:
            for entry in version['files']:
                path = root / 'versions' / version['id'] / entry['name']
                if path != changed: assert not path.exists(), ('unchanged owned file left', entry['name'])
        result['checks']['uninstallHashOwnedOnlyPreservesModifiedUnknownAndProfile'] = 'PASS'
        result['status'] = 'PASS' if all(v == 'PASS' for v in result['checks'].values()) else 'PASS_WITH_NOT_RUN'
    except Exception as error:
        result['status'] = 'FAIL'; result['error'] = str(error)
        raise
    finally:
        close_owned()
        (out / 'result.json').write_text(json.dumps(result, indent=2) + '\n', 'utf-8')
        print(json.dumps({'status': result['status'], 'result': str(out / 'result.json')}))
if __name__ == '__main__': main()
