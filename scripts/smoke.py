"""Three real local peer processes, unique disposable profiles, no remote server.
Does not print invitations/keys or inspect existing user profiles. Keeps evidence
and profiles under artifacts/smoke-<uuid>; never recursively deletes files.
"""
import argparse
import base64
import hashlib
from collections import deque
import json
import os
from pathlib import Path
import queue
import subprocess
import threading
import time
import uuid


class Peer:
    def __init__(self, exe, profile):
        self.exe, self.profile = exe, profile
        self.events = queue.Queue(maxsize=256)
        self.last = None
        self.errors = deque(maxlen=80)
        env = dict(os.environ)
        env["VOLNA_TRACE"] = "1"
        self.process = subprocess.Popen(
            [str(exe), "--headless", "--script", "--data-dir", str(profile), "--auto-network", "off"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", env=env, creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        threading.Thread(target=self.read, daemon=True).start()
        threading.Thread(target=self.read_errors, daemon=True).start()

    def read_errors(self):
        for line in self.process.stderr:
            self.errors.append(line.strip())

    def read(self):
        for line in self.process.stdout:
            try:
                event = json.loads(line)
                self.events.put(event, timeout=1)
            except (ValueError, queue.Full):
                pass

    def send(self, op, **fields):
        self.process.stdin.write(json.dumps({"op": op, **fields}, ensure_ascii=False) + "\n")
        self.process.stdin.flush()

    def wait(self, predicate, timeout=25):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise AssertionError(f"Peer exited: {self.process.returncode}; {list(self.errors)[-5:]}")
            try:
                event = self.events.get(timeout=.25)
            except queue.Empty:
                continue
            if event.get("event") == "state":
                self.last = event
            if predicate(event):
                return event
        safe = {"status": self.last.get("status"), "peers": len(self.last["peers"]),
                "rooms": len(self.last["rooms"]), "messages": len(messages(self.last))} if self.last else None
        raise AssertionError(f"Timed out waiting for peer state (keys omitted): {safe}; metadata trace: {list(self.errors)[-20:]}")

    def state(self, predicate=lambda s: True):
        return self.wait(lambda e: e.get("event") == "state" and predicate(e))

    def stop(self):
        if self.process.poll() is None:
            self.send("quit")
            try:
                self.process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                self.process.terminate()
                self.process.wait(timeout=5)
                raise AssertionError("Graceful shutdown timed out")


def messages(state):
    return [m for r in state["rooms"] for c in r["messages"] for m in c["items"]]


def has_text(state, text):
    return any(m["text"] == text for m in messages(state))


def local_invite(room, address):
    raw = room["invite"].split(":", 1)[1]
    obj = json.loads(base64.urlsafe_b64decode(raw + "=" * (-len(raw) % 4)))
    obj["peers"] = [address]
    return "volna1:" + base64.urlsafe_b64encode(json.dumps(obj, separators=(",", ":")).encode()).decode().rstrip("=")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    binary_hash = hashlib.sha256(exe.read_bytes()).hexdigest().upper()
    root = Path(__file__).resolve().parent.parent / "artifacts" / ("smoke-" + str(uuid.uuid4()))
    root.mkdir(parents=True, exist_ok=False)
    peers, checks = [], []
    def start(name):
        p = Peer(exe, root / name)
        peers.append(p)
        return p
    try:
        a = start("alice")
        a.state(lambda s: bool(s["addresses"]))
        a.send("nickname", name="Alice")
        a.send("create", name="Local mesh test")
        sa = a.state(lambda s: bool(s["rooms"]) and len(s["rooms"][0]["channels"]) == 3)
        room = sa["rooms"][0]
        room_id = room["id"]
        channel = next(c["id"] for c in room["channels"] if c["kind"] == "Text")
        address_a = next(x for x in sa["addresses"] if "/ip4/127.0.0.1/" in x)
        peer_a = sa["peer"]
        a.send("send", room=room_id, channel=channel, text="hello from alice")
        a.state(lambda s: has_text(s, "hello from alice"))
        b = start("bob")
        b.state(lambda s: bool(s["addresses"]))
        b.send("nickname", name="Bob")
        b.send("join", invite=local_invite(room, address_a))
        sb = b.state(lambda s: has_text(s, "hello from alice"))
        assert sb["peer"] != peer_a
        address_b = next(x for x in sb["addresses"] if "/ip4/127.0.0.1/" in x)
        b.send("send", room=room_id, channel=channel, text="hello from bob")
        a.state(lambda s: has_text(s, "hello from bob"))
        checks.append("two independent profiles exchange signed encrypted messages")
        a.stop()
        b.send("send", room=room_id, channel=channel, text="creator is offline")
        sb = b.state(lambda s: has_text(s, "creator is offline"))
        c = start("carol")
        c.state(lambda s: bool(s["addresses"]))
        c.send("nickname", name="Carol")
        c.send("join", invite=local_invite(sb["rooms"][0], address_b))
        c.state(lambda s: has_text(s, "hello from alice") and has_text(s, "creator is offline"))
        c.send("send", room=room_id, channel=channel, text="third peer, no creator")
        b.state(lambda s: has_text(s, "third peer, no creator"))
        checks.append("third peer joins and syncs from a replica while creator is stopped")
        payload = bytes(range(256)) * 1024
        source = root / "payload.bin"
        source.write_bytes(payload)
        # Two maximum-size files in one missing-history batch exercise page encoding.
        b.send("file", room=room_id, channel=channel, path=str(source))
        b.send("file", room=room_id, channel=channel, path=str(source))
        sc = c.state(lambda s: len([m for m in messages(s) if m["attachment"] == "payload.bin"]) == 2)
        attachment = next(m for m in messages(sc) if m["attachment"] == "payload.bin")
        dest = root / "received.bin"
        c.send("save", room=room_id, message=attachment["id"], path=str(dest))
        c.wait(lambda e: e.get("event") == "saved")
        assert dest.read_bytes() == payload
        c.send("save", room=room_id, message=attachment["id"], path=str(dest))
        c.wait(lambda e: e.get("event") == "notice")
        assert dest.read_bytes() == payload
        checks.append("maximum attachments replicate, verify and save without overwriting existing files")
        a = start("alice")
        a.send("dial", address=address_b)
        sa = a.state(lambda s: has_text(s, "third peer, no creator") and len([m for m in messages(s) if m["attachment"]]) == 2)
        assert sa["peer"] == peer_a
        assert len({m["id"] for m in messages(sa)}) == len(messages(sa))
        checks.append("identity survives restart; missing history and large-file pages recover without duplicates")
        original = next(m for m in messages(sa) if m["text"] == "hello from alice")
        c.send("edit", room=room_id, message=original["id"], text="forged edit")
        c.wait(lambda e: e.get("event") == "notice")
        c.state(lambda s: has_text(s, "hello from alice") and not has_text(s, "forged edit"))
        a.send("edit", room=room_id, message=original["id"], text="edited by alice")
        c.state(lambda s: has_text(s, "edited by alice"))
        a.send("delete", room=room_id, message=original["id"])
        c.state(lambda s: not has_text(s, "edited by alice") and not has_text(s, "hello from alice"))
        checks.append("foreign edit denied; author edit and delete reach other replicas")
        for p in peers:
            p.stop()
        result = {"status": "PASS", "checks": checks, "platform": "windows-x64", "scope": "three local real peer processes; no WAN/audio hardware claim"}
        assert hashlib.sha256(exe.read_bytes()).hexdigest().upper() == binary_hash
        result["binarySha256"] = binary_hash
        (root / "result.json").write_text(json.dumps(result, indent=2), encoding="utf-8")
        print(json.dumps(result, indent=2))
        print("Evidence:", root / "result.json")
    finally:
        for p in peers:
            if p.process.poll() is None:
                p.process.terminate()
                p.process.wait(timeout=5)


if __name__ == "__main__":
    main()
