"""Exercise real libp2p Circuit Relay processes entirely on loopback.

This verifies the relay code path and optional relay failover, not real NAT,
CGNAT, public Internet reachability, WebRTC TURN, or physical media devices.
Only newly-created test profiles under artifacts/UUID are used. No files are
deleted, no router/firewall settings are changed, and no secret invites or media
URLs are written to the report.

Expected application flags:
  --relay-server --port PORT --public-address /ip4/127.0.0.1/tcp/PORT
  --relay ADDR (repeatable), --no-mdns, --relay-only
Expected headless state: peer, addresses, rooms, peers and either top-level
connection_routes or network.connection_routes entries {peer,address,relayed}.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import threading
import time
import uuid


def sha256(path):
    return hashlib.sha256(path.read_bytes()).hexdigest().upper()


def safe_error(value):
    text = str(value)
    text = re.sub(r"volna1:[A-Za-z0-9_-]+", "<secret-invite>", text)
    text = re.sub(r"#token=[A-Za-z0-9_-]+", "#token=<redacted>", text)
    text = re.sub(r"Bearer\s+\S+", "Bearer <redacted>", text)
    return text[:2000]


def free_loopback_port():
    # Release the ephemeral bind immediately before launching our own server.
    # A rare port collision is a test infrastructure failure, not a PASS.
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


def routes(state):
    value = state.get("connection_routes")
    if value is None:
        value = state.get("network", {}).get("connection_routes")
    return value


def safe_network(state):
    result = {"peer": state.get("peer"), "connectedPeers": len(state.get("peers", []))}
    result["routes"] = [{"peer": item.get("peer"), "address": item.get("address"), "relayed": item.get("relayed")}
                        for item in (routes(state) or []) if isinstance(item, dict)][:128]
    network = state.get("network", {})
    if isinstance(network, dict):
        result["counters"] = {key: value for key, value in network.items()
                              if isinstance(value, (int, float, bool))}
    return result


class Peer:
    def __init__(self, exe, profile, name, extra_args):
        self.name = name
        self.latest = None
        self.violation = None
        self.client_ids = set()
        self.condition = threading.Condition()
        self.stderr_tail = []
        env = dict(os.environ)
        env.pop("VOLNA_TRACE", None)
        self.process = subprocess.Popen(
            [str(exe), "--headless", "--script", "--data-dir", str(profile), "--auto-network", "off", *extra_args],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            text=True, encoding="utf-8", env=env,
            creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0),
        )
        threading.Thread(target=self._read, daemon=True).start()
        threading.Thread(target=self._read_errors, daemon=True).start()

    def _read_errors(self):
        for line in self.process.stderr:
            with self.condition:
                self.stderr_tail.append(safe_error(line.strip()))
                self.stderr_tail = self.stderr_tail[-5:]
                self.condition.notify_all()

    def _inspect_routes(self, state):
        for item in routes(state) or []:
            if not isinstance(item, dict) or item.get("peer") not in self.client_ids:
                continue
            if item.get("relayed") is not True or "/p2p-circuit" not in str(item.get("address", "")):
                self.violation = f"{self.name}: direct client-to-client path appeared despite --relay-only"

    def _read(self):
        for line in self.process.stdout:
            if len(line) > 4 * 1024 * 1024:
                continue
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if event.get("event") != "state":
                continue
            with self.condition:
                self.latest = event
                self._inspect_routes(event)
                self.condition.notify_all()

    def observe_clients(self, client_ids):
        with self.condition:
            self.client_ids.update(client_ids)
            if self.latest:
                self._inspect_routes(self.latest)

    def send(self, op, **fields):
        if self.process.poll() is not None:
            raise AssertionError(f"{self.name}: process is not running")
        self.process.stdin.write(json.dumps({"op": op, **fields}, ensure_ascii=False) + "\n")
        self.process.stdin.flush()

    def wait(self, predicate, label, timeout=45):
        deadline = time.monotonic() + timeout
        with self.condition:
            while time.monotonic() < deadline:
                if self.violation:
                    raise AssertionError(self.violation)
                if self.process.poll() is not None:
                    raise AssertionError(f"{self.name}: exited while {label}; diagnostics={self.stderr_tail}")
                if self.latest is not None and predicate(self.latest):
                    return self.latest
                self.condition.wait(timeout=min(.25, max(0, deadline - time.monotonic())))
        state = self.latest or {}
        raise AssertionError(f"{self.name}: timed out while {label}; "
                             f"peerCount={len(state.get('peers', []))}, "
                             f"roomCount={len(state.get('rooms', []))}, "
                             f"status={safe_error(state.get('status', ''))}")

    def stop(self):
        if self.process.poll() is not None:
            return
        self.send("quit")
        try:
            self.process.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.process.terminate()
            self.process.wait(timeout=5)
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


def relay_address(base, peer):
    return f"{base}/p2p/{peer}"


def circuit_address(relay, peer):
    return f"{relay}/p2p-circuit/p2p/{peer}"


def reservation(state, relay, own_peer=None):
    expected = circuit_address(relay, own_peer or state["peer"])
    return expected if expected in state.get("addresses", []) else None


def relayed_route(state, target_peer, relay):
    value = routes(state)
    assert isinstance(value, list), "Headless state must expose active connection_routes"
    marker = relay + "/p2p-circuit"
    return any(isinstance(item, dict) and item.get("peer") == target_peer
               and item.get("relayed") is True and marker in str(item.get("address", ""))
               for item in value)


def messages(state):
    return [message for room in state.get("rooms", [])
            for channel in room.get("messages", []) for message in channel.get("items", [])]


def has_text(state, text):
    return any(message.get("text") == text for message in messages(state))


def invite_with_routes(room, addresses):
    encoded = room["invite"].split(":", 1)[1]
    value = json.loads(base64.urlsafe_b64decode(encoded + "=" * (-len(encoded) % 4)))
    # Peers is outside the immutable owner descriptor. Only the known local
    # relay circuit addresses are included; the secret remains in process RAM.
    value["peers"] = addresses
    return "volna1:" + base64.urlsafe_b64encode(json.dumps(value, separators=(",", ":")).encode()).decode().rstrip("=")


def parse_args():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--project-root", type=Path)
    parser.add_argument("--timeout", type=float, default=45)
    parser.add_argument("--single-relay", action="store_true", help="Skip failover; explicitly recorded as NOT_RUN")
    parser.add_argument("--allow-manual-failover", action="store_true", help="Allow explicit dial only after automatic recovery timed out; report mode stays manual")
    args = parser.parse_args()
    assert 10 <= args.timeout <= 120, "Timeout must be between 10 and 120 seconds"
    return args


def main():
    args = parse_args()
    exe = args.exe.resolve(strict=True)
    assert exe.is_file(), "Executable must be a regular file"
    binary_hash = sha256(exe)
    project = (args.project_root or Path(__file__).resolve().parent.parent).resolve(strict=True)
    root = project / "artifacts" / ("internet-" + str(uuid.uuid4()))
    root.mkdir(parents=True, exist_ok=False)
    all_processes, clients, checks = [], [], []
    evidence = {"failover": {"status": "NOT_RUN"}, "network": {}, "reservations": {}}
    result = None

    def start(name, flags, client=False):
        peer = Peer(exe, root / name, name, flags)
        all_processes.append(peer)
        if client:
            clients.append(peer)
        return peer

    def watch_all_client_routes():
        ids = {peer.latest["peer"] for peer in clients if peer.latest and peer.latest.get("peer")}
        for peer in clients:
            peer.observe_clients(ids)

    def make_relay(name):
        port = free_loopback_port()
        base = f"/ip4/127.0.0.1/tcp/{port}"
        process = start(name, ["--relay-server", "--port", str(port), "--public-address", base, "--no-mdns"])
        state = process.wait(lambda s: s.get("peer") and relay_address(base, s["peer"]) in s.get("addresses", []),
                             "relay listener and public address", args.timeout)
        return process, relay_address(base, state["peer"])

    try:
        r1, primary = make_relay("relay-one")
        r2, secondary = (None, None) if args.single_relay else make_relay("relay-two")
        configured = [primary] + ([secondary] if secondary else [])
        flags = ["--no-mdns", "--relay-only"]
        for address in configured:
            flags.extend(["--relay", address])
        a = start("alice", flags, client=True)
        sa = a.wait(lambda s: reservation(s, primary), "primary relay reservation", args.timeout)
        a.send("nickname", name="Alice")
        a.send("create", name="Circuit Relay local verification")
        sa = a.wait(lambda s: bool(s.get("rooms")) and len(s["rooms"][0].get("channels", [])) == 3,
                    "community bootstrap", args.timeout)
        room = sa["rooms"][0]
        room_id = room["id"]
        channel = next(c["id"] for c in room["channels"] if c["kind"] == "Text")
        initial = "history over a circuit " + uuid.uuid4().hex[:8]
        a.send("send", room=room_id, channel=channel, text=initial)
        a.wait(lambda s: has_text(s, initial), "local message persistence", args.timeout)
        b = start("bob", flags, client=True)
        sb = b.wait(lambda s: reservation(s, primary), "second peer primary reservation", args.timeout)
        assert sa["peer"] != sb["peer"], "Independent profiles must have different identities"
        watch_all_client_routes()
        b.send("join", invite=invite_with_routes(room, [circuit_address(primary, sa["peer"])]))
        sb = b.wait(lambda s: has_text(s, initial) and relayed_route(s, sa["peer"], primary),
                    "encrypted history over primary circuit", args.timeout)
        sa = a.wait(lambda s: relayed_route(s, sb["peer"], primary), "primary route observed at both ends", args.timeout)
        reply = "reply over primary circuit " + uuid.uuid4().hex[:8]
        b.send("send", room=room_id, channel=channel, text=reply)
        a.wait(lambda s: has_text(s, reply), "bidirectional messages over primary circuit", args.timeout)
        evidence["network"]["primaryAlice"] = safe_network(a.latest)
        evidence["network"]["primaryBob"] = safe_network(b.latest)
        evidence["reservations"]["primary"] = {"alice": circuit_address(primary, sa["peer"]), "bob": circuit_address(primary, sb["peer"])}
        checks.append("Two independent clients reserve Circuit Relay addresses and exchange encrypted history/messages over observed relayed paths")

        active_relay = primary
        if secondary:
            # A second configured relay must have an accepted reservation before
            # testing a route to it. Some implementations reserve lazily on loss.
            r1.stop()
            a.wait(lambda s: reservation(s, secondary), "secondary relay reservation after primary exit", args.timeout)
            b.wait(lambda s: reservation(s, secondary), "second peer secondary reservation after primary exit", args.timeout)
            recovered = "after primary relay stopped " + uuid.uuid4().hex[:8]
            b.send("send", room=room_id, channel=channel, text=recovered)
            mode = "auto"
            try:
                a.wait(lambda s: has_text(s, recovered) and relayed_route(s, sb["peer"], secondary),
                       "automatic secondary-relay recovery", args.timeout)
            except AssertionError:
                if not args.allow_manual_failover or a.violation or b.violation:
                    raise
                mode = "manual"
                a.send("dial", address=circuit_address(secondary, sb["peer"]))
                b.send("dial", address=circuit_address(secondary, sa["peer"]))
                a.wait(lambda s: has_text(s, recovered) and relayed_route(s, sb["peer"], secondary),
                       "explicit switch to secondary relay", args.timeout)
            b.wait(lambda s: relayed_route(s, sa["peer"], secondary), "secondary route observed at both ends", args.timeout)
            assert r1.process.poll() == 0, "Primary relay must remain stopped throughout recovery"
            evidence["failover"] = {"status": "PASS", "mode": mode, "primaryStopped": True}
            evidence["network"]["secondaryAlice"] = safe_network(a.latest)
            evidence["network"]["secondaryBob"] = safe_network(b.latest)
            evidence["reservations"]["secondary"] = {"alice": circuit_address(secondary, sa["peer"]), "bob": circuit_address(secondary, sb["peer"])}
            checks.append("Automatic relay failover restores messages/history after the primary process stops" if mode == "auto"
                          else "An explicit switch to a second relay restores messages/history; automatic failover was not proven")
            active_relay = secondary
        else:
            evidence["failover"] = {"status": "NOT_RUN", "reason": "Single-relay mode explicitly selected"}

        # A relay is only a transport hop. A new participant must be able to
        # recover the community from Bob after its creator Alice is offline.
        owner_id = sa["peer"]
        a.stop()
        offline = "creator offline, replica available " + uuid.uuid4().hex[:8]
        b.send("send", room=room_id, channel=channel, text=offline)
        sb = b.wait(lambda s: has_text(s, offline), "replica local persistence", args.timeout)
        replica_room = next(r for r in sb["rooms"] if r["id"] == room_id)
        c_flags = ["--no-mdns", "--relay-only", "--relay", active_relay]
        c = start("carol", c_flags, client=True)
        sc = c.wait(lambda s: reservation(s, active_relay), "third peer relay reservation", args.timeout)
        assert sc["peer"] not in (owner_id, sb["peer"])
        watch_all_client_routes()
        c.send("join", invite=invite_with_routes(replica_room, [circuit_address(active_relay, sb["peer"])]))
        sc = c.wait(lambda s: has_text(s, initial) and has_text(s, reply) and has_text(s, offline)
                    and relayed_route(s, sb["peer"], active_relay), "history through replica while creator is stopped", args.timeout)
        late = "late join via replica and circuit " + uuid.uuid4().hex[:8]
        c.send("send", room=room_id, channel=channel, text=late)
        b.wait(lambda s: has_text(s, late) and relayed_route(s, sc["peer"], active_relay), "late-join bidirectional circuit traffic", args.timeout)
        assert a.process.poll() == 0, "Creator must remain stopped during replica recovery"
        assert len({m["id"] for m in messages(sc)}) == len(messages(sc)), "Replicated history contains duplicate message ids"
        evidence["network"]["replicaBob"] = safe_network(b.latest)
        evidence["network"]["lateCarol"] = safe_network(c.latest)
        checks.append("A third client joins and recovers history through a replica and relay while the creator is stopped")
        assert not any(client.violation for client in clients), "Relay-only route invariant failed"
        for process in reversed(all_processes):
            process.stop()
        assert sha256(exe) == binary_hash, "Tested executable changed during the run"
        result = {"status": "PASS", "binarySha256": binary_hash, "platform": "windows-x64" if os.name == "nt" else sys.platform,
                  "checks": checks, "evidence": evidence,
                  "scope": "Real local libp2p Circuit Relay processes and encrypted application traffic on loopback only",
                  "realNatTested": False,
                  "notTested": ["Public Internet and real NAT/CGNAT", "Router/firewall traversal", "WebRTC TURN and physical media", "Prolonged relay load or hostile relay operators"]}
    except Exception as error:
        result = {"status": "FAIL", "binarySha256": binary_hash, "error": safe_error(error),
                  "completedChecks": checks, "evidence": evidence,
                  "scope": "Loopback Circuit Relay code path only; no real NAT/CGNAT claim", "realNatTested": False}
    finally:
        for process in reversed(all_processes):
            process.cleanup()
    (root / "result.json").write_text(json.dumps(result, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"status": result["status"], "checks": checks, "error": result.get("error"),
                      "failover": evidence["failover"], "evidence": str(root / "result.json"), "realNatTested": False}, ensure_ascii=False, indent=2))
    return 0 if result["status"] == "PASS" else 1


if __name__ == "__main__":
    sys.exit(main())
