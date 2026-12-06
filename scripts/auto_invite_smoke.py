"""Original automatic invite, fresh profiles, warm and public cold restarts.

Local scope uses --auto-network local; public scope tests the startup default.
No manual IP, port, relay, dial, network configuration, or invite rewriting.
Public scope contacts the public discovery/relay network; real CGNAT is not tested.
Uses Python builtins,
keeps its own profiles/evidence, and never recursively deletes files.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import time
import uuid


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest().upper()


def safe_error(value):
    text = str(value)
    text = re.sub(r"volna\d+:[A-Za-z0-9_-]+", "<secret-invite>", text)
    text = re.sub(r"http://127\.0\.0\.1:\d+/[^\s\"']*", "<local-media-url>", text)
    text = re.sub(r"Bearer\s+\S+", "Bearer <redacted>", text)
    return text[:2000]


def room_in(state, room_id):
    return next((room for room in state.get("rooms", []) if room.get("id") == room_id), None)


def messages(state, room_id):
    room = room_in(state, room_id) or {}
    return [message for channel in room.get("messages", []) for message in channel.get("items", [])]


def has_text(state, room_id, text):
    return any(message.get("text") == text for message in messages(state, room_id))


NETWORK_SCOPE = "local"

def auto_ready(state):
    network = state.get("network", {})
    assert network.get("relays", []) == [], "Test must not configure relay nodes"
    assert network.get("auto_mode") == NETWORK_SCOPE, "Unexpected automatic transport scope"
    return network.get("auto_enabled") is True and network.get("auto_ready") is True \
        and bool(re.fullmatch(r"[0-9a-fA-F]{64}", network.get("auto_endpoint", "")))


def connected(state, room_id, remote_peer, remote_endpoint):
    room = room_in(state, room_id)
    if not auto_ready(state) or not room:
        return False
    connection = room.get("connection", {})
    routes = [route for route in state.get("network", {}).get("connection_routes", []) if route.get("peer") == remote_peer]
    assert all(route.get("transport") == "automatic" and (NETWORK_SCOPE != "local" or route.get("relayed") is False)
               and str(route.get("address", "")).startswith(f"iroh:{remote_endpoint} / ") for route in routes), \
        "Expected the pinned remote automatic endpoint without native fallback"
    return connection.get("phase") == "ready" and connection.get("can_call") is True \
        and remote_peer in state.get("peers", []) and bool(routes)


def evidence_snapshot(peer, room_id):
    state = peer.latest or {}
    network = state.get("network", {})
    room = room_in(state, room_id) or {}
    return {"peer": state.get("peer"), "connection": room.get("connection"),
            "auto_enabled": network.get("auto_enabled"), "auto_ready": network.get("auto_ready"),
            "auto_endpoint": network.get("auto_endpoint"),
            "auto_mode": network.get("auto_mode"),
            "auto_status": safe_error(network.get("auto_status", "")),
            "routes": [{"peer": route.get("peer"), "address": safe_error(route.get("address", "")),
                        "relayed": route.get("relayed"), "transport": route.get("transport"), "path": route.get("path")} for route in network.get("connection_routes", [])],
            "messageCount": len(messages(state, room_id))}


class Peer:
    ALLOWED_OPS = frozenset(("create", "join", "send", "nickname", "quit", "refresh"))

    def __init__(self, exe, profile, name):
        self.name = name
        self.latest = None
        self.notice = ""
        self.operations = []
        self.condition = threading.Condition()
        env = dict(os.environ)
        env.pop("VOLNA_TRACE", None)
        self.process = subprocess.Popen(
            [str(exe), "--headless", "--script", "--data-dir", str(profile),
             *(["--auto-network", "local"] if NETWORK_SCOPE == "local" else []), "--no-mdns"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", env=env,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._drain_errors, daemon=True).start()

    def _drain_errors(self):
        for _ in self.process.stderr:
            pass

    def _read(self):
        for line in self.process.stdout:
            if len(line) > 4 * 1024 * 1024:
                continue
            try:
                event = json.loads(line)
            except ValueError:
                continue
            with self.condition:
                if event.get("event") == "state":
                    self.latest = event
                elif event.get("event") == "notice":
                    self.notice = safe_error(event.get("message", ""))
                self.condition.notify_all()

    def send(self, op, **fields):
        assert op in self.ALLOWED_OPS, "Manual network controls are forbidden in this test"
        assert self.process.poll() is None, f"{self.name}: process exited"
        self.operations.append(op)
        self.process.stdin.write(json.dumps({"op": op, **fields}, ensure_ascii=False) + "\n")
        self.process.stdin.flush()

    def wait(self, predicate, label, deadline):
        with self.condition:
            while time.monotonic() < deadline:
                if self.process.poll() is not None:
                    raise AssertionError(f"{self.name}: exited while {label}; notice={self.notice}")
                if self.latest is not None and predicate(self.latest):
                    return self.latest
                self.condition.wait(timeout=min(.1, max(0, deadline - time.monotonic())))
        state = self.latest or {}
        phases = [room.get("connection", {}).get("phase") for room in state.get("rooms", [])]
        raise AssertionError(f"{self.name}: timed out while {label}; phases={phases}, notice={self.notice}")

    def stop(self):
        if self.process.poll() is not None:
            assert self.process.returncode == 0, f"{self.name}: nonzero exit"
            return
        self.send("quit")
        try:
            self.process.wait(timeout=8)
        except subprocess.TimeoutExpired:
            self.cleanup()
            raise AssertionError(f"{self.name}: graceful shutdown timed out")
        assert self.process.returncode == 0, f"{self.name}: nonzero exit"

    def cleanup(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait(timeout=5)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--project-root", type=Path)
    parser.add_argument("--scope",choices=["local","public"],default="local")
    parser.add_argument("--timeout", type=float, default=20, help="Shared startup/reconnect deadline per stage")
    args = parser.parse_args()
    global NETWORK_SCOPE
    NETWORK_SCOPE=args.scope
    assert 10 <= args.timeout <= 60, "Timeout must be between 10 and 60 seconds"
    exe = args.exe.resolve(strict=True)
    assert exe.is_file(), "Executable must be a regular file"
    binary_hash = sha256(exe)
    project = (args.project_root or Path(__file__).resolve().parent.parent).resolve(strict=True)
    root = project / "artifacts" / ("auto-invite-" + str(uuid.uuid4()))
    root.mkdir(parents=True, exist_ok=False)
    processes, checks, evidence = [], [], {}

    def deadline():
        return time.monotonic() + args.timeout

    def start(name):
        peer = Peer(exe, root / name, name)
        processes.append(peer)
        return peer

    try:
        a = start("alice")
        a.wait(lambda state: bool(state.get("peer")) and auto_ready(state), "automatic local endpoint readiness", deadline())
        a.send("create", name="Original automatic invite")
        sa = a.wait(lambda state: auto_ready(state) and bool(state.get("rooms"))
                    and bool(state["rooms"][0].get("invite")) and len(state["rooms"][0].get("channels", [])) == 3,
                    "fresh original invitation", deadline())
        original_invite = sa["rooms"][0]["invite"]
        assert isinstance(original_invite, str) and 0 < len(original_invite.encode()) <= 16384, "Invalid original invitation size"
        room_id = sa["rooms"][0]["id"]
        channel = next(channel["id"] for channel in sa["rooms"][0]["channels"] if channel["kind"] == "Text")
        owner_id = sa["peer"]
        owner_endpoint = sa["network"]["auto_endpoint"]
        initial = "original ticket history " + uuid.uuid4().hex[:8]
        a.send("send", room=room_id, channel=channel, text=initial)
        a.wait(lambda state: has_text(state, room_id, initial), "local history persistence", deadline())
        b = start("bob")
        sb = b.wait(lambda state: bool(state.get("peer")) and auto_ready(state), "second automatic local endpoint readiness", deadline())
        other_id = sb["peer"]
        other_endpoint = sb["network"]["auto_endpoint"]
        assert other_id != owner_id, "Independent profiles must have different identities"
        assert other_endpoint != owner_endpoint, "Independent profiles must have different automatic endpoint identities"
        # Deliberately pass the exact opaque string. Do not decode/re-encode it.
        b.send("join", invite=original_invite)
        joined_by = deadline()
        b.wait(lambda state: has_text(state, room_id, initial) and connected(state, room_id, owner_id, owner_endpoint),
               "original invitation and encrypted history", joined_by)
        a.wait(lambda state: connected(state, room_id, other_id, other_endpoint), "automatic path observed at both ends", joined_by)
        reply = "no manual address " + uuid.uuid4().hex[:8]
        b.send("send", room=room_id, channel=channel, text=reply)
        a.wait(lambda state: has_text(state, room_id, reply), "bidirectional chat", deadline())
        evidence["originalInvite"] = {"sha256": hashlib.sha256(original_invite.encode()).hexdigest().upper(),
                                      "utf8Bytes": len(original_invite.encode()), "transferredUnchanged": True}
        evidence["initial"] = {"alice": evidence_snapshot(a, room_id), "bob": evidence_snapshot(b, room_id)}
        checks.append("Original room invitation connects two fresh identities and synchronizes bidirectional chat without manual network controls")

        b.stop()
        missed_b = "while Bob is stopped " + uuid.uuid4().hex[:8]
        a.send("send", room=room_id, channel=channel, text=missed_b)
        a.wait(lambda state: has_text(state, room_id, missed_b), "message saved while Bob is offline", deadline())
        restart_b_by = deadline()
        b = start("bob")
        sb = b.wait(lambda state: state.get("peer") == other_id and state.get("network", {}).get("auto_endpoint") == other_endpoint
                    and has_text(state, room_id, missed_b) and connected(state, room_id, owner_id, owner_endpoint),
                    "Bob warm restart and history recovery", restart_b_by)
        a.wait(lambda state: connected(state, room_id, other_id, other_endpoint), "Bob restart route observed at Alice", restart_b_by)
        after_b = "Bob identity survived " + uuid.uuid4().hex[:8]
        b.send("send", room=room_id, channel=channel, text=after_b)
        a.wait(lambda state: has_text(state, room_id, after_b), "chat after Bob restart", deadline())
        evidence["bobRestart"] = {"alice": evidence_snapshot(a, room_id), "bob": evidence_snapshot(b, room_id)}
        checks.append("Bob restarts with the same identity and receives missing history while Alice remains online, without another invitation")

        a.stop()
        missed_a = "while creator is stopped " + uuid.uuid4().hex[:8]
        b.send("send", room=room_id, channel=channel, text=missed_a)
        b.wait(lambda state: has_text(state, room_id, missed_a), "replica message persistence", deadline())
        restart_a_by = deadline()
        a = start("alice")
        sa = a.wait(lambda state: state.get("peer") == owner_id and state.get("network", {}).get("auto_endpoint") == owner_endpoint
                    and has_text(state, room_id, missed_a) and connected(state, room_id, other_id, other_endpoint),
                    "creator warm restart through stored replica hints", restart_a_by)
        b.wait(lambda state: connected(state, room_id, owner_id, owner_endpoint), "creator restart route observed at replica", restart_a_by)
        final_text = "creator returned automatically " + uuid.uuid4().hex[:8]
        a.send("send", room=room_id, channel=channel, text=final_text)
        b.wait(lambda state: has_text(state, room_id, final_text), "chat after creator restart", deadline())
        for peer in (a, b):
            ids = [message["id"] for message in messages(peer.latest, room_id)]
            assert len(ids) == len(set(ids)), "History contains duplicate message IDs"
        evidence["aliceRestart"] = {"alice": evidence_snapshot(a, room_id), "bob": evidence_snapshot(b, room_id)}
        checks.append("Creator restarts with the same identity, reconnects through authenticated stored replica hints, and recovers history without manual addresses")
        if NETWORK_SCOPE == "public":
            a.stop()
            b.stop()
            a = start("alice")
            b = start("bob")
            cold_by = deadline()
            a.wait(lambda state: state.get("peer") == owner_id and connected(state, room_id, other_id, other_endpoint),
                   "both profiles cold restart with stored contacts", cold_by)
            b.wait(lambda state: state.get("peer") == other_id and connected(state, room_id, owner_id, owner_endpoint),
                   "both profiles reconnect through the public network", cold_by)
            cold_text = "both returned automatically " + uuid.uuid4().hex[:8]
            a.send("send", room=room_id, channel=channel, text=cold_text)
            b.wait(lambda state: has_text(state, room_id, cold_text), "chat after full cold restart", deadline())
            c = start("charlie")
            c.wait(auto_ready, "new participant endpoint readiness", deadline())
            c.send("join", invite=original_invite)
            c.wait(lambda state: has_text(state, room_id, cold_text) and connected(state, room_id, owner_id, owner_endpoint),
                   "original invitation after both profiles restarted", deadline())
            evidence["coldRestart"] = {"alice": evidence_snapshot(a, room_id), "bob": evidence_snapshot(b, room_id),
                                       "newParticipant": evidence_snapshot(c, room_id)}
            checks.append("Both profiles cold restart; a new participant joins with the exact original pre-restart invitation through the public network")
        for peer in reversed(processes):
            peer.stop()
        assert sha256(exe) == binary_hash, "Tested executable changed during the run"
        result = {"status": "PASS", "binarySha256": binary_hash, "checks": checks, "evidence": evidence,
                  "scope": "Original automatic invitations and warm restarts, scope=" + NETWORK_SCOPE, "publicNetworkUsed":NETWORK_SCOPE=="public",
                  "realNatTested": False, "publicNetworkTested": NETWORK_SCOPE == "public", "transportMode": NETWORK_SCOPE,
                  "commands": [peer.operations for peer in processes],
                  "notTested": ["Physical two-computer WAN/NAT/CGNAT", "Physical media devices",
                                "Independent DNS/PKARR lookup success and specific address-change telemetry"]
                               + (["Full cold restart without public lookup"] if NETWORK_SCOPE == "local" else [])}
    except Exception as error:
        result = {"status": "FAIL", "binarySha256": binary_hash, "error": safe_error(error),
                  "completedChecks": checks, "evidence": evidence, "realNatTested": False,
                  "scope": "Original automatic invitation, scope=" + NETWORK_SCOPE}
    finally:
        cleanup_errors = []
        for peer in reversed(processes):
            try:
                peer.cleanup()
            except Exception as error:
                cleanup_errors.append(safe_error(error))
        if cleanup_errors:
            result["status"] = "FAIL"
            result["cleanupErrors"] = cleanup_errors
    (root / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"status": result["status"], "error": result.get("error"), "checks": checks,
                      "evidence": str(root / "result.json"), "realNatTested": False}, ensure_ascii=False, indent=2))
    return 0 if result["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
