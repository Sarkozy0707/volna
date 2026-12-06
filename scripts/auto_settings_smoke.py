"""OFF preference persistence only; not an invite, media, WAN or CGNAT test.

Uses one fresh profile, no peers or manually configured addresses. Keeps evidence
and profiles; never deletes files. Does not launch anything until explicitly run.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import sqlite3
import subprocess
import threading
import time
import uuid


def sha256(path):
    with path.open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest().upper()


class Peer:
    def __init__(self, exe, profile, evidence, label, extra, owned):
        self.events = queue.Queue(maxsize=64)
        self.stderr = (evidence / f"{label}.stderr.txt").open("x", encoding="utf-8")
        self.args = [str(exe), "--data-dir", str(profile), "--headless", "--script", "--no-mdns", *extra]
        env = dict(os.environ)
        env.pop("VOLNA_TRACE", None)
        try:
            self.process = subprocess.Popen(self.args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                stderr=self.stderr, text=True, encoding="utf-8", env=env,
                creationflags=getattr(subprocess, "CREATE_NO_WINDOW", 0))
        except Exception:
            self.stderr.close()
            raise
        owned.append(self)  # Only these Popen handles may be terminated.
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        for line in self.process.stdout:
            try:
                event = json.loads(line)
                self.events.put(event, timeout=.2)
            except (ValueError, queue.Full):
                continue

    def send(self, value):
        self.process.stdin.write(json.dumps(value) + "\n")
        self.process.stdin.flush()

    def off_state(self, timeout=20):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise AssertionError(f"Owned peer exited with code {self.process.returncode}")
            try:
                event = self.events.get(timeout=.2)
            except queue.Empty:
                continue
            if event.get("event") == "notice":
                raise AssertionError("Unexpected notice during settings-only test")
            if event.get("event") != "state":
                continue
            network = event.get("network", {})
            expected = {"auto_mode": "off", "auto_enabled": False, "auto_ready": False, "auto_endpoint": ""}
            assert all(key in network and type(network[key]) is type(value) and network[key] == value
                       for key, value in expected.items()), "Expected OFF, disabled and no automatic endpoint"
            assert network.get("relays") == [] and event.get("rooms") == [], "Fresh settings test must not configure peers or communities"
            return {key: network[key] for key in expected}
        raise AssertionError("Timed out waiting for an OFF state")

    def stop(self):
        if self.process.poll() is None:
            self.send({"op": "quit"})
            self.process.wait(timeout=10)
        assert self.process.returncode == 0, "Graceful shutdown failed"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--exe", type=Path, required=True)
    parser.add_argument("--artifacts", type=Path, help="Evidence parent; default: project artifacts/")
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    parent = (args.artifacts or Path(__file__).resolve().parent.parent / "artifacts").resolve()
    evidence = parent / ("auto-settings-" + str(uuid.uuid4()))
    evidence.mkdir(parents=True, exist_ok=False)
    profile = evidence / "profile"
    profile.mkdir()
    owned = []
    result = {"scope": "automatic OFF preference persistence only", "status": "FAIL",
              "exe": str(exe), "binarySha256Before": sha256(exe), "checks": {}}
    try:
        first = Peer(exe, profile, evidence, "initial-off", ["--auto-network", "off"], owned)
        result["checks"]["explicitOffStartup"] = first.off_state()
        first.send({"op": "auto_network", "enabled": False})
        result["checks"]["idempotentOffState"] = first.off_state()
        first.stop()  # FIFO stdin ensures the OFF command precedes quit.
        with sqlite3.connect((profile / "volna.sqlite3").as_uri() + "?mode=ro", uri=True) as db:
            row = db.execute("SELECT value FROM meta WHERE key=?", ("automatic_internet",)).fetchone()
        assert row is not None and row[0] == b"off", "Explicit OFF was not persisted; do not start a default-mode process"
        result["checks"]["explicitOffStored"] = True
        # Deliberately omit --auto-network: persisted OFF must override public default.
        second = Peer(exe, profile, evidence, "restart-no-override", [], owned)
        result["checks"]["restartWithoutOverride"] = second.off_state()
        second.stop()
        result["status"] = "PASS"
    except Exception as error:
        result["error"] = f"{type(error).__name__}: {error}"
    finally:
        for peer in owned:
            try:
                if peer.process.poll() is None:
                    try:
                        peer.stop()
                    except Exception:
                        if peer.process.poll() is None:
                            peer.process.terminate()
                            try:
                                peer.process.wait(timeout=5)
                            except subprocess.TimeoutExpired:
                                peer.process.kill()
                                peer.process.wait(timeout=5)
            except Exception as error:
                result.update(status="FAIL", cleanupError=type(error).__name__)
            finally:
                peer.stderr.close()
        result["ownedProcesses"] = [{"pid": p.process.pid, "args": p.args, "exitCode": p.process.returncode} for p in owned]
        try:
            result["binarySha256After"] = sha256(exe)
        except OSError:
            result["binarySha256After"] = None
        if result["binarySha256After"] != result["binarySha256Before"]:
            result.update(status="FAIL", error="Binary changed during settings test")
        report = evidence / "result.json"
        report.write_text(json.dumps(result, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")
        print(json.dumps({"status": result["status"], "result": str(report)}))
    return 0 if result["status"] == "PASS" else 1


if __name__ == "__main__":
    raise SystemExit(main())
