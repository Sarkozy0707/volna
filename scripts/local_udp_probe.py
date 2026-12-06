"""Owned UDP sockets only: compare own interface -> own loopback delivery.

No device capture, external destination, interface/firewall/route modification.
Only bindable local host IPv4 addresses are used. No addresses are persisted.
"""
import json
import hashlib
import socket
from pathlib import Path

script_sha = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
addresses = {'127.0.0.1'}
addresses.update(item[4][0] for item in socket.getaddrinfo(socket.gethostname(), None, socket.AF_INET, socket.SOCK_DGRAM))
results = []
for address in sorted(addresses):
  for destination in dict.fromkeys(['127.0.0.1', address]):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as server, socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
        server.bind((destination, 0))
        server.settimeout(0.25)
        client.settimeout(0.25)
        result = {'source': 'loopback' if address.startswith('127.') else 'own-interface', 'destination': 'loopback' if destination.startswith('127.') else 'same-own-interface'}
        try:
            result['stage'] = 'bind-local'
            client.bind((address, 0))
            result['stage'] = 'send-to-loopback'
            client.sendto(b'volna-owned-probe', server.getsockname())
            result['stage'] = 'receive-at-loopback'
            value, source = server.recvfrom(128)
            assert value == b'volna-owned-probe'
            server.sendto(b'volna-owned-reply', source)
            assert client.recv(128) == b'volna-owned-reply'
            result['stage'] = 'round-trip-complete'
            result['roundTrip'] = True
        except OSError as error:
            result.update(roundTrip=False, errorCode=error.winerror if hasattr(error, 'winerror') else error.errno)
        results.append(result)
assert hashlib.sha256(Path(__file__).read_bytes()).hexdigest() == script_sha
output = Path(__file__).resolve().parents[1] / 'artifacts' / 'local-udp-probe-final.json'
output.write_text(json.dumps({'method': 'two own UDP sockets, local IPv4 bound source -> own loopback or same local interface', 'scriptSha256': script_sha, 'results': results}, indent=2) + '\n', 'utf-8')
print(output)
