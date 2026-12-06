"""Fresh profiles: persisted theme, invalid input, sticky room-open result and real native framebuffer.
No physical media or user profiles; all owned processes are closed and artifacts kept.
"""
import argparse
import hashlib
import json
from pathlib import Path
import queue
import subprocess
import threading
import time
import uuid

class Peer:
    def __init__(self, exe, profile):
        self.events = queue.Queue(maxsize=256)
        self.process = subprocess.Popen([str(exe), '--data-dir', str(profile), '--headless', '--script', '--auto-network', 'off', '--no-mdns'],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, encoding='utf-8', creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
        threading.Thread(target=self.read, daemon=True).start()
        threading.Thread(target=self.read_errors, daemon=True).start()
    def read(self):
        for line in self.process.stdout:
            try:
                self.events.put(json.loads(line), timeout=.2)
            except (ValueError, queue.Full):
                pass
    def read_errors(self):
        for line in self.process.stderr:
            try:
                self.events.put({'event': 'input_error', 'message': line.strip()}, timeout=.2)
            except queue.Full:
                pass
    def send(self, op, **fields):
        self.process.stdin.write(json.dumps({'op': op, **fields}, ensure_ascii=False) + '\n')
        self.process.stdin.flush()
    def wait(self, predicate, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise AssertionError('Owned application exited prematurely')
            try:
                event = self.events.get(timeout=.2)
            except queue.Empty:
                continue
            if predicate(event):
                return event
        raise AssertionError('Timed out waiting for expected local state')
    def state(self, predicate=lambda s: True):
        return self.wait(lambda e: e.get('event') == 'state' and predicate(e))
    def stop(self):
        if self.process.poll() is None:
            self.send('quit')
            self.process.wait(timeout=10)
        assert self.process.returncode == 0, 'Nonzero graceful shutdown'
    def cleanup(self):
        if self.process.poll() is None:
            self.process.terminate()
            self.process.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--exe', type=Path, required=True)
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    root = Path(__file__).resolve().parent.parent / 'artifacts' / ('ui-themes-' + str(uuid.uuid4()))
    root.mkdir(parents=True, exist_ok=False)
    profile = root / 'profile'
    digest = hashlib.sha256(exe.read_bytes()).hexdigest().upper()
    owned = []
    result = {'status': 'FAIL', 'binarySha256': digest, 'scope': 'Isolated current-host preferences and native render; not protocol/release acceptance', 'checks': [], 'screenshots': [],
              'notTested': ['Manual clicks and keyboard', 'DPI/accessibility', 'Physical media', 'Physical WAN/CGNAT', 'New MLS protocol']}
    def start():
        p = Peer(exe, profile)
        owned.append(p)
        return p
    try:
        p = start()
        p.state(lambda s: s.get('theme') == 'signal')
        result['checks'].append('Fresh profile defaults to Signal')
        p.send('theme', theme='daylight')
        p.state(lambda s: s.get('theme') == 'daylight')
        p.send('theme', theme='unknown-theme')
        p.wait(lambda e: e.get('event') == 'input_error' and 'Тема должна быть signal или daylight' in e.get('message', ''))
        p.send('refresh')
        p.state(lambda s: s.get('theme') == 'daylight')
        result['checks'].append('Unknown theme rejected without changing applied preference')
        p.send('join', invite='invalid-invitation')
        failed = p.state(lambda s: bool(s.get('room_open_failed')))
        assert 0 < len(failed['room_open_failed']['request_id']) <= 64
        assert 0 < len(failed['room_open_failed']['message']) <= 512
        assert failed['rooms'] == []
        p.send('refresh')
        p.state(lambda s: s.get('room_open_failed') == failed['room_open_failed'])
        result['checks'].append('Failed form has a bounded request-correlated error repeated in later snapshots')
        p.send('nickname', name='Алексей')
        p.send('create', name='Своя компания')
        state = p.state(lambda s: bool(s['rooms']) and s['rooms'][0]['channels'] and s.get('room_opened'))
        room = state['rooms'][0]
        channel = next(c['id'] for c in room['channels'] if c['kind'] == 'Text')
        assert state['room_opened']['room_id'] == room['id']
        assert state.get('room_open_failed') is None
        assert state['room_opened']['request_id']
        for text in ['Добро пожаловать в нашу волну. Это настоящее локальное сообщество.', 'Сообщения сохраняются на устройстве. Пригласите друга, чтобы начать общение.', 'Камера и демонстрация экрана доступны в голосовой комнате.']:
            p.send('send', room=room['id'], channel=channel, text=text)
            p.state(lambda s: any(m['text'] == text for r in s['rooms'] for c in r['messages'] for m in c['items']))
        p.send('join', invite=room['invite'])
        previous_request = state['room_opened']['request_id']
        reopened = p.state(lambda s: s.get('room_opened', {}).get('room_id') == room['id'] and s['room_opened']['request_id'] != previous_request)
        result['checks'].append('Joining an existing community produces a new request-correlated success result')
        p.stop()
        for theme in ['daylight', 'signal']:
            p = start()
            if theme == 'daylight':
                p.state(lambda s: s.get('theme') == theme)
                result['checks'].append('Daylight restored after restart')
            else:
                p.state()
                p.send('theme', theme=theme)
                p.state(lambda s: s.get('theme') == theme)
            p.stop()
            screenshot = root / (theme + '-native.png')
            run = subprocess.run([str(exe), '--data-dir', str(profile), '--auto-network', 'off', '--no-mdns', '--screenshot', str(screenshot)],
                stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=35, creationflags=getattr(subprocess, 'CREATE_NO_WINDOW', 0))
            assert run.returncode == 0 and screenshot.is_file() and screenshot.stat().st_size > 10000, 'Native render failed'
            result['screenshots'].append(str(screenshot))
            result['checks'].append(theme + ' real app-owned framebuffer rendered')
        p = start()
        p.state(lambda s: s.get('theme') == 'signal')
        p.stop()
        result['checks'].append('Signal restored after restart')
        assert hashlib.sha256(exe.read_bytes()).hexdigest().upper() == digest
        result['status'] = 'PASS'
    except Exception as error:
        result['error'] = type(error).__name__ + ': ' + str(error)
    finally:
        for peer in owned:
            peer.cleanup()
        (root / 'result.json').write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding='utf-8')
        print(json.dumps({'status': result['status'], 'evidence': str(root / 'result.json'), 'screenshots': result['screenshots'], 'error': result.get('error')}, ensure_ascii=False))
    return 0 if result['status'] == 'PASS' else 1

if __name__ == '__main__':
    raise SystemExit(main())
