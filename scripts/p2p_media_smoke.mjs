/**
 * WebRTC opaque-packet P2P tunnel through a real local Circuit Relay.
 * Media sources are generated sine audio and two animated canvas tracks. This
 * script never requests a microphone, camera, desktop, existing browser profile,
 * or remote service. Test profiles and screenshots stay under artifacts/UUID.
 *
 * No physical NAT/CGNAT result is implied by this loopback code-path check.
 * Usage: node scripts/p2p_media_smoke.mjs --exe ABSOLUTE_VOLNA_EXE
 * Optional: --edge ABSOLUTE_EDGE_EXE --project-root ABSOLUTE_PROJECT_ROOT
 */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { readFile, writeFile, mkdir, access } from 'node:fs/promises';
import { request as httpRequest } from 'node:http';
import { createServer } from 'node:net';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';

const options = Object.create(null);
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i];
  if (!['--exe', '--edge', '--project-root'].includes(key) || !process.argv[i + 1]) {
    throw new Error('Expected --exe PATH [--edge PATH] [--project-root PATH]');
  }
  options[key] = process.argv[i + 1];
}
if (!options['--exe']) throw new Error('--exe is required');
const projectRoot = path.resolve(options['--project-root'] ?? path.join(path.dirname(fileURLToPath(import.meta.url)), '..'));
const executable = path.resolve(options['--exe']);
const edgeExecutable = path.resolve(options['--edge'] ?? 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe');
await Promise.all([access(executable), access(edgeExecutable)]);
const binaryDigest = async () => createHash('sha256').update(await readFile(executable)).digest('hex').toUpperCase();
const binarySha256 = await binaryDigest();
const artifactRoot = path.join(projectRoot, 'artifacts', `p2p-media-${randomUUID()}`);
await mkdir(artifactRoot, { recursive: true });
const secrets = new Set();
function rememberSecrets(...values) { for (const value of values) if (value && secrets.size < 32) secrets.add(value); }
const peers = [];
const checks = [];
const metrics = {};
const clientPeerIds = new Set();
let clientFlags = [];
let relayAddress;
const sleep = ms => new Promise(resolve => setTimeout(resolve, ms));

function safeError(value) {
  let text = String(value?.message ?? value);
  for (const secret of secrets) if (secret) text = text.split(secret).join('<redacted>');
  return text.replace(/http:\/\/127\.0\.0\.1:\d+\/[^\s"']*/g, '<local-media-url>').slice(0, 2500);
}

async function eventually(label, callback, timeoutMs = 45000) {
  const deadline = Date.now() + timeoutMs;
  let last;
  while (Date.now() < deadline) {
    for (const peer of peers) assert(!peer.routeViolation, peer.routeViolation);
    last = await callback();
    if (last) return last;
    await sleep(350);
  }
  throw new Error(`Timed out: ${label}`);
}

class Peer {
  constructor(name, extraArgs = []) {
    this.name = name;
    this.state = null;
    this.exitCode = null;
    this.exited = false;
    this.notice = '';
    this.isRelay = extraArgs.includes('--relay-server');
    this.routeViolation = null;
    this.listeners = new Set();
    const testEnv = { ...process.env };
    delete testEnv.VOLNA_TRACE;
    this.process = spawn(executable, ['--auto-network', 'off', '--headless', '--script', '--data-dir', path.join(artifactRoot, name), ...extraArgs], {
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
      env: testEnv,
    });
    this.closed = new Promise(resolve => this.process.once('close', (code, signal) => {
      this.exited = true;
      this.exitCode = code ?? signal;
      for (const listener of this.listeners) listener();
      resolve();
    }));
    this.process.once('error', () => { this.exited = true; });
    const lines = createInterface({ input: this.process.stdout });
    lines.on('line', line => {
      if (line.length > 4 * 1024 * 1024) return;
      let event;
      try { event = JSON.parse(line); } catch { return; }
      if (event.event === 'state') {
        this.state = event;
        if (!this.isRelay && event.peer) {
          clientPeerIds.add(event.peer);
          for (const peer of peers) if (!peer.isRelay) inspectRoutes(peer);
        }
        if (typeof event.media_url === 'string' && event.media_url) {
          try { rememberSecrets(event.media_url, mediaAuth(event.media_url).token); } catch { /* Wait for a valid bound API URL. */ }
        }
      }
      if (event.event === 'notice') this.notice = safeError(event.message);
      for (const listener of this.listeners) listener();
    });
    // Drain diagnostics, without retaining or echoing private profile output.
    this.process.stderr.on('data', () => {});
    this.process.stdin.on('error', () => {});
  }
  send(op, values = {}) {
    assert(!this.exited, `${this.name}: process exited`);
    this.process.stdin.write(JSON.stringify({ op, ...values }) + '\n');
  }
  async wait(predicate, label, timeoutMs = 30000) {
    return new Promise((resolve, reject) => {
      const finish = (error, state) => {
        clearTimeout(timer);
        this.listeners.delete(check);
        error ? reject(error) : resolve(state);
      };
      const check = () => {
        try {
          if (this.routeViolation) finish(new Error(this.routeViolation));
          else if (this.exited) finish(new Error(`${this.name}: exited while ${label}`));
          else if (this.state && predicate(this.state)) finish(null, this.state);
        } catch (error) { finish(error); }
      };
      const timer = setTimeout(() => finish(new Error(`${this.name}: ${label}; peers=${this.state?.peers?.length ?? 0}, rooms=${this.state?.rooms?.length ?? 0}, notice=${this.notice}`)), timeoutMs);
      this.listeners.add(check);
      check();
    });
  }
  async stop() {
    if (this.exited) return;
    this.send('quit');
    const graceful = await Promise.race([this.closed.then(() => true), sleep(8000).then(() => false)]);
    if (!graceful) { this.process.kill(); await this.closed; throw new Error(`${this.name}: graceful shutdown timed out`); }
    assert.equal(this.exitCode, 0, `${this.name}: nonzero shutdown`);
  }
  async kill() {
    if (!this.exited) { this.process.kill(); await Promise.race([this.closed, sleep(5000)]); }
  }
}

function connectionRoutes(state) { return state?.connection_routes ?? state?.network?.connection_routes; }
function inspectRoutes(peer) {
  for (const route of connectionRoutes(peer.state) ?? []) {
    if (clientPeerIds.has(route.peer) && (route.relayed !== true || !String(route.address ?? '').includes('/p2p-circuit'))) {
      peer.routeViolation = `${peer.name}: direct client-to-client signalling appeared despite --relay-only`;
    }
  }
}
function requireCircuitRoute(peer, target) {
  const routes = connectionRoutes(peer.state);
  assert(Array.isArray(routes), 'Headless state must expose active connection_routes');
  inspectRoutes(peer);
  assert(!peer.routeViolation, peer.routeViolation);
  return routes.some(route => route.peer === target && route.relayed === true && String(route.address ?? '').includes(relayAddress + '/p2p-circuit'));
}
function tunnelCounters(peer) {
  const network = peer.state?.network;
  assert(network && ['tunnel_sent', 'tunnel_received', 'tunnel_sent_bytes', 'tunnel_received_bytes']
    .every(key => Number.isSafeInteger(network[key]) && network[key] >= 0), 'Headless network must expose nonnegative tunnel datagram and payload-byte counters');
  return { sent: network.tunnel_sent, received: network.tunnel_received,
    sentBytes: network.tunnel_sent_bytes, receivedBytes: network.tunnel_received_bytes };
}
function sustainedTunnelFlow(before, after) {
  return after.sent > before.sent + 3 && after.received > before.received + 3
    && after.sentBytes > before.sentBytes + 8192 && after.receivedBytes > before.receivedBytes + 8192;
}
async function unusedLoopbackPort() {
  const server = createServer();
  await new Promise((resolve, reject) => { server.once('error', reject); server.listen(0, '127.0.0.1', resolve); });
  const port = server.address().port;
  await new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
  return port;
}
function startPeer(name, extraArgs = clientFlags) { const peer = new Peer(name, extraArgs); peers.push(peer); return peer; }
function messages(state) { return state.rooms.flatMap(room => room.messages.flatMap(channel => channel.items)); }
function hasText(state, text) { return messages(state).some(message => message.text === text); }
function loopback(state) { return state.addresses.find(address => address.startsWith(relayAddress + '/p2p-circuit/') && address.endsWith('/p2p/' + state.peer)); }
function inviteFor(room, address) {
  const invite = JSON.parse(Buffer.from(room.invite.split(':', 2)[1], 'base64url').toString('utf8'));
  invite.peers = [address];
  const value = 'volna1:' + Buffer.from(JSON.stringify(invite)).toString('base64url');
  rememberSecrets(value);
  return value;
}
function mediaAuth(value) {
  const url = new URL(value);
  assert.equal(url.hostname, '127.0.0.1', 'Media API must bind loopback');
  const token = new URLSearchParams(url.hash.slice(1)).get('token');
  assert(token && token.length >= 32, 'No media authorization token');
  return { origin: url.origin, token };
}
function panelUrl(value, room, channel) {
  const url = new URL(value);
  url.searchParams.set('test', '1');
  const fragment = new URLSearchParams(url.hash.slice(1));
  fragment.set('room', room);
  fragment.set('channel', channel);
  url.hash = fragment.toString();
  rememberSecrets(url.href);
  return url.href;
}

async function api(auth, route, { headers = {}, body, method = body === undefined ? 'GET' : 'POST' } = {}) {
  return fetch(auth.origin + route, {
    method,
    headers: { Authorization: `Bearer ${auth.token}`, ...(body === undefined ? {} : { 'Content-Type': 'application/json' }), ...headers },
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(6000),
  });
}

async function foreignHostStatus(auth) {
  const url = new URL(auth.origin);
  return new Promise((resolve, reject) => {
    const request = httpRequest({ hostname: '127.0.0.1', port: url.port, path: '/api/health', method: 'GET',
      headers: { Host: 'untrusted.invalid', Authorization: `Bearer ${auth.token}` } }, response => {
      response.resume(); response.on('end', () => resolve(response.statusCode));
    });
    request.setTimeout(5000, () => request.destroy(new Error('Host check timeout')));
    request.once('error', reject);
    request.end();
  });
}

async function apiBoundaries(auth) {
  const missing = await fetch(auth.origin + '/api/health', { signal: AbortSignal.timeout(5000) });
  assert.equal(missing.status, 401, 'Missing authorization must fail');
  const wrong = await api(auth, '/api/health', { headers: { Authorization: 'Bearer invalid' } });
  assert.equal(wrong.status, 401, 'Wrong authorization must fail');
  const good = await api(auth, '/api/health');
  assert.equal(good.status, 200, 'Valid local authorization must work');
  const origin = await api(auth, '/api/health', { headers: { Origin: 'https://untrusted.invalid' } });
  assert.equal(origin.status, 403, 'Foreign Origin must fail');
  assert.equal(origin.headers.get('access-control-allow-origin'), null, 'No permissive CORS');
  assert.equal(await foreignHostStatus(auth), 403, 'Foreign Host must fail');
  const noClient = await api(auth, '/api/state');
  assert.equal(noClient.status, 409, 'Control/state requires a panel lease');
  const oversized = await api(auth, '/api/attach', { body: { client_id: randomUUID(), force: false, padding: 'x'.repeat(100 * 1024) } });
  assert.equal(oversized.status, 413, 'Local JSON request size must be bounded');
  checks.push('Loopback API rejects missing/wrong bearer, foreign Origin/Host and missing client lease');
}

class CDP {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 0;
    this.pending = new Map();
    this.exceptions = 0;
    socket.addEventListener('message', event => {
      const message = JSON.parse(String(event.data));
      if (message.method === 'Runtime.exceptionThrown') this.exceptions++;
      const pending = this.pending.get(message.id);
      if (!pending) return;
      this.pending.delete(message.id); clearTimeout(pending.timer);
      message.error ? pending.reject(new Error(`CDP ${pending.method}: ${message.error.code}`)) : pending.resolve(message.result);
    });
    socket.addEventListener('close', () => {
      for (const pending of this.pending.values()) { clearTimeout(pending.timer); pending.reject(new Error('CDP closed')); }
      this.pending.clear();
    });
  }
  static async connect(url) {
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => { socket.addEventListener('open', resolve, { once: true }); socket.addEventListener('error', () => reject(new Error('CDP connection failed')), { once: true }); });
    return new CDP(socket);
  }
  send(method, params = {}, sessionId) {
    const id = ++this.nextId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => { this.pending.delete(id); reject(new Error(`CDP timeout: ${method}`)); }, 20000);
      this.pending.set(id, { resolve, reject, timer, method });
      this.socket.send(JSON.stringify({ id, method, params, ...(sessionId ? { sessionId } : {}) }));
    });
  }
  async page(url) {
    const { targetId } = await this.send('Target.createTarget', { url: 'about:blank' });
    const { sessionId } = await this.send('Target.attachToTarget', { targetId, flatten: true });
    await this.send('Runtime.enable', {}, sessionId);
    await this.send('Page.enable', {}, sessionId);
    await this.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false }, sessionId);
    await this.send('Page.navigate', { url }, sessionId);
    return sessionId;
  }
  async evaluate(sessionId, expression) {
    const result = await this.send('Runtime.evaluate', { expression, awaitPromise: true, returnByValue: true }, sessionId);
    if (result.exceptionDetails) throw new Error(`Page command failed: ${safeError(result.result?.description ?? result.exceptionDetails.text)}`);
    return result.result?.value;
  }
  async test(sessionId, method, ...args) {
    assert(/^[a-zA-Z]+$/.test(method));
    return this.evaluate(sessionId, `window.volnaTest[${JSON.stringify(method)}](...${JSON.stringify(args)})`);
  }
  async ready(sessionId) { return eventually('media test panel ready', () => this.evaluate(sessionId, 'Boolean(window.volnaTest && window.volnaTest.ready)')); }
  async screenshot(sessionId, file) {
    const { data } = await this.send('Page.captureScreenshot', { format: 'png', captureBeyondViewport: false }, sessionId);
    await writeFile(file, Buffer.from(data, 'base64'));
  }
}

let edge;
let edgeClosed;
let cdp;
async function startBrowser() {
  const browserProfile = path.join(artifactRoot, 'edge-profile');
  await mkdir(browserProfile);
  edge = spawn(edgeExecutable, [
    '--headless=new', '--remote-debugging-port=0', `--user-data-dir=${browserProfile}`,
    '--no-first-run', '--no-default-browser-check', '--disable-background-networking',
    '--disable-component-update', '--disable-sync', '--disable-domain-reliability',
    '--metrics-recording-only', '--autoplay-policy=no-user-gesture-required', '--mute-audio', 'about:blank',
  ], { windowsHide: true, stdio: ['ignore', 'ignore', 'ignore'] });
  edgeClosed = new Promise(resolve => edge.once('close', resolve));
  edge.once('error', () => {});
  const endpoint = await eventually('isolated Edge debugging endpoint', async () => {
    try {
      const lines = (await readFile(path.join(browserProfile, 'DevToolsActivePort'), 'utf8')).trim().split(/\r?\n/);
      if (/^\d+$/.test(lines[0]) && lines[1]?.startsWith('/devtools/browser/')) return `ws://127.0.0.1:${lines[0]}${lines[1]}`;
    } catch { /* File appears only after the owned browser starts. */ }
    if (edge.exitCode !== null) throw new Error('Isolated Edge exited before CDP was ready');
    return null;
  }, 20000);
  cdp = await CDP.connect(endpoint);
}

function liveTrack(stats, source) { return stats.localTracks?.some(track => track.source === source && track.readyState === 'live'); }
function received(stats, remotePeer) {
  if (stats.media_route !== 'p2p' || stats.ice_serversCount !== 0) return null;
  return stats.peers?.find(peer => peer.peer === remotePeer && peer.connectionState === 'connected'
    && peer.inboundAudioPackets > 5 && peer.inboundAudioBytes > 0 && peer.inboundVideoPackets > 5
    && peer.pcConfiguration?.iceServersCount === 0 && peer.pcConfiguration?.iceTransportPolicy === 'all'
    && peer.selectedPair?.remoteAddress === '127.0.0.1' && peer.selectedPair?.remoteProtocol === 'udp'
    && ['camera', 'screen'].every(source => peer.videos?.some(video => video.source === source && video.width > 0 && video.height > 0
      && video.readyState >= 2 && video.trackState === 'live')));
}
async function configureP2P(page) {
  await cdp.test(page, 'configureNetwork', { relays: [relayAddress], media_route: 'p2p', ice_servers: [], relay_only: false });
  const stats = await cdp.test(page, 'stats');
  assert.equal(stats.media_route, 'p2p', 'Rust must accept the P2P media route');
  assert.equal(stats.ice_serversCount, 0, 'P2P media test must not configure STUN/TURN servers');
}
function negotiation(stats, remotePeer) {
  const peer = stats.peers?.find(item => item.peer === remotePeer);
  const counters = peer?.negotiation ?? {};
  return { peer,
    offersSent: Number(counters.offersSent ?? 0), offersReceived: Number(counters.offersReceived ?? 0),
    collisions: Number(counters.collisions ?? 0), ignoredOffers: Number(counters.ignoredOffers ?? 0),
    iceRestarts: Number(counters.iceRestarts ?? 0), candidatesAdded: Number(counters.candidatesAdded ?? 0),
    queuedCandidates: Number(counters.queuedCandidates ?? 0),
  };
}
function negotiationSummary(value) {
  const { peer, ...counters } = value;
  return { ...counters, connectionState: peer?.connectionState, signalingState: peer?.signalingState,
    inboundAudioPackets: peer?.inboundAudioPackets, inboundVideoPackets: peer?.inboundVideoPackets };
}
function summary(stats) {
  return { callActive: Boolean(stats.call), controls: stats.controls, media_route: stats.media_route, ice_serversCount: stats.ice_serversCount,
    errors:stats.errors,
    localTracks: stats.localTracks?.map(({ kind, source, readyState, enabled }) => ({ kind, source, readyState, enabled })),
    peers: stats.peers?.map(peer => ({ connectionState: peer.connectionState, iceConnectionState: peer.iceConnectionState,
      signalingState: peer.signalingState, negotiation: peer.negotiation,
      pcConfiguration: peer.pcConfiguration,
      selectedPair: peer.selectedPair ? { remoteAddress: peer.selectedPair.remoteAddress, remotePort: peer.selectedPair.remotePort,
        remoteProtocol: peer.selectedPair.remoteProtocol, localCandidateType: peer.selectedPair.localCandidateType, remoteCandidateType: peer.selectedPair.remoteCandidateType } : null,
      inboundAudioPackets: peer.inboundAudioPackets, inboundVideoPackets: peer.inboundVideoPackets,
      inboundAudioBytes: peer.inboundAudioBytes, inboundVideoBytes: peer.inboundVideoBytes,
      videos: peer.videos?.map(({ source, width, height, readyState, trackState }) => ({ source, width, height, readyState, trackState })) })) };
}

async function main() {
  const relayPort = await unusedLoopbackPort();
  const relayBase = `/ip4/127.0.0.1/tcp/${relayPort}`;
  const relay = startPeer('circuit-relay', ['--relay-server', '--port', String(relayPort), '--public-address', relayBase, '--no-mdns']);
  const relayState = await relay.wait(state => state.peer && state.addresses.includes(relayBase + '/p2p/' + state.peer), 'Circuit Relay public listener');
  relayAddress = relayBase + '/p2p/' + relayState.peer;
  clientFlags = ['--no-mdns', '--relay-only', '--relay', relayAddress];
  const a = startPeer('alice');
  await a.wait(state => loopback(state) && state.media_url, 'local API and peer listener');
  a.send('nickname', { name: 'Алексей' });
  a.send('create', { name: 'P2P медиа · тест' });
  const sa = await a.wait(state => state.rooms[0]?.channels.length === 3 && loopback(state), 'community bootstrap');
  const room = sa.rooms[0];
  const voice = room.channels.find(channel => channel.kind === 'Voice').id;
  const text = room.channels.find(channel => channel.kind === 'Text').id;
  a.send('send', { room: room.id, channel: text, text: 'media fixture ready' });
  await a.wait(state => hasText(state, 'media fixture ready'), 'local fixture persistence');
  const b = startPeer('bob');
  await b.wait(state => loopback(state) && state.media_url, 'local API and peer listener');
  b.send('nickname', { name: 'Мария' });
  b.send('join', { invite: inviteFor(room, loopback(sa)) });
  const sb = await b.wait(state => hasText(state, 'media fixture ready'), 'encrypted P2P history');
  assert.notEqual(sa.peer, sb.peer, 'Profiles must have different identities');
  await Promise.all([
    a.wait(() => requireCircuitRoute(a, sb.peer), 'Alice relayed signalling route'),
    b.wait(() => requireCircuitRoute(b, sa.peer), 'Bob relayed signalling route'),
  ]);
  metrics.signallingRoutes = { alice: connectionRoutes(a.state), bob: connectionRoutes(b.state) };
  checks.push('Two separate Rust identities connect through encrypted peer signalling');

  const authA = mediaAuth(sa.media_url);
  await apiBoundaries(authA);
  await startBrowser();
  const pageA = await cdp.page(panelUrl(sa.media_url, room.id, voice));
  const pageB = await cdp.page(panelUrl(sb.media_url, room.id, voice));
  await Promise.all([cdp.ready(pageA), cdp.ready(pageB)]);
  await Promise.all([configureP2P(pageA), configureP2P(pageB)]);
  assert.equal((await cdp.test(pageA, 'stats')).localTracks.length, 0, 'Page load must not capture media');
  assert.equal((await cdp.test(pageB, 'stats')).localTracks.length, 0, 'Page load must not capture media');
  const conflict = await api(authA, '/api/attach', { body: { client_id: randomUUID(), force: false } });
  assert.equal(conflict.status, 409, 'A second page cannot silently take over capture');
  checks.push('Panel does not capture on load and rejects a conflicting client lease');

  await Promise.all([cdp.test(pageA, 'join', room.id, voice), cdp.test(pageB, 'join', room.id, voice)]);
  await Promise.all([cdp.test(pageA, 'startSynthetic', { audio: true, camera: true, screen: true }),
    cdp.test(pageB, 'startSynthetic', { audio: true, camera: true, screen: true })]);
  let statsA, statsB;
  await eventually('bidirectional audio plus simultaneous camera and screen RTP', async () => {
    [statsA, statsB] = await Promise.all([cdp.test(pageA, 'stats'), cdp.test(pageB, 'stats')]);
    metrics.lastA=summary(statsA);metrics.lastB=summary(statsB);
    return received(statsA, sb.peer) && received(statsB, sa.peer);
  });
  metrics.initialA = summary(statsA); metrics.initialB = summary(statsB);
  assert.equal(cdp.exceptions, 0, 'Media panel must start without uncaught script exceptions');
  checks.push('Audio, camera and screen RTP decode through loopback UDP proxies with no configured ICE servers');
  const beforeTunnelA = tunnelCounters(a), beforeTunnelB = tunnelCounters(b);
  const beforeRtpA = received(statsA, sb.peer), beforeRtpB = received(statsB, sa.peer);
  await eventually('opaque tunnel datagrams and real RTP keep increasing after connection setup', async () => {
    [statsA, statsB] = await Promise.all([cdp.test(pageA, 'stats'), cdp.test(pageB, 'stats')]);
    const nowA = tunnelCounters(a), nowB = tunnelCounters(b);
    const rtpA = received(statsA, sb.peer), rtpB = received(statsB, sa.peer);
    return sustainedTunnelFlow(beforeTunnelA, nowA) && sustainedTunnelFlow(beforeTunnelB, nowB)
      && rtpA && rtpB && rtpA.inboundAudioPackets > beforeRtpA.inboundAudioPackets + 3
      && rtpB.inboundAudioPackets > beforeRtpB.inboundAudioPackets + 3
      && rtpA.inboundVideoPackets > beforeRtpA.inboundVideoPackets + 3
      && rtpB.inboundVideoPackets > beforeRtpB.inboundVideoPackets + 3;
  });
  metrics.tunnelFlow = { beforeAlice: beforeTunnelA, beforeBob: beforeTunnelB,
    afterAlice: tunnelCounters(a), afterBob: tunnelCounters(b) };
  checks.push('Rust opaque tunnel send/receive counters grow alongside fresh audio/video RTP over observed Circuit Relay routes');

  // Restart both ends at once to exercise perfect-negotiation glare. Packet
  // counters alone are insufficient: the old media transport can keep flowing
  // while signalling is stuck in have-local-offer, so require stable as well.
  const glareAttempts = [];
  let observedGlare = false;
  metrics.iceGlare = { status: 'RUNNING', attempts: glareAttempts };
  for (let attempt = 1; attempt <= 3 && !observedGlare; attempt++) {
    [statsA, statsB] = await Promise.all([cdp.test(pageA, 'stats'), cdp.test(pageB, 'stats')]);
    const beforeA = negotiation(statsA, sb.peer);
    const beforeB = negotiation(statsB, sa.peer);
    assert(beforeA.peer && beforeB.peer, 'Missing connected peers before ICE restart');
    await Promise.all([cdp.test(pageA, 'restartIce'), cdp.test(pageB, 'restartIce')]);
    let afterA, afterB;
    await eventually('concurrent ICE restart returns to stable signalling and carries new RTP', async () => {
      [statsA, statsB] = await Promise.all([cdp.test(pageA, 'stats'), cdp.test(pageB, 'stats')]);
      afterA = negotiation(statsA, sb.peer); afterB = negotiation(statsB, sa.peer);
      metrics.iceGlare.latest = { attempt, beforeA: negotiationSummary(beforeA), beforeB: negotiationSummary(beforeB),
        afterA: negotiationSummary(afterA), afterB: negotiationSummary(afterB) };
      return received(statsA, sb.peer) && received(statsB, sa.peer)
        && afterA.peer.signalingState === 'stable' && afterB.peer.signalingState === 'stable'
        && afterA.offersSent > beforeA.offersSent && afterB.offersSent > beforeB.offersSent
        && afterA.offersReceived > beforeA.offersReceived && afterB.offersReceived > beforeB.offersReceived
        && afterA.iceRestarts > beforeA.iceRestarts && afterB.iceRestarts > beforeB.iceRestarts
        && afterA.peer.inboundAudioPackets > beforeA.peer.inboundAudioPackets + 3
        && afterB.peer.inboundAudioPackets > beforeB.peer.inboundAudioPackets + 3
        && afterA.peer.inboundVideoPackets > beforeA.peer.inboundVideoPackets + 3
        && afterB.peer.inboundVideoPackets > beforeB.peer.inboundVideoPackets + 3;
    }, 35000);
    const collisions = afterA.collisions + afterB.collisions - beforeA.collisions - beforeB.collisions;
    const ignoredOffers = afterA.ignoredOffers + afterB.ignoredOffers - beforeA.ignoredOffers - beforeB.ignoredOffers;
    glareAttempts.push({ attempt, collisions, ignoredOffers,
      beforeA: negotiationSummary(beforeA), beforeB: negotiationSummary(beforeB),
      afterA: negotiationSummary(afterA), afterB: negotiationSummary(afterB) });
    observedGlare = collisions > 0 && ignoredOffers > 0;
  }
  metrics.iceGlare = { status: observedGlare ? 'PASS' : 'NOT_OBSERVED', attempts: glareAttempts };
  assert(observedGlare, 'ICE restart recovered, but an offer collision and ignored offer were not observed; glare coverage is NOT_OBSERVED');
  checks.push('Simultaneous ICE restarts produce observed offer glare and recover stable signalling with increasing RTP');

  await cdp.test(pageA, 'controls', { mic: false });
  await eventually('microphone disabled on outgoing track', async () => {
    const stats = await cdp.test(pageA, 'stats');
    return stats.controls.mic === false && stats.localTracks.some(track => track.kind === 'audio' && track.enabled === false);
  });
  await cdp.test(pageB, 'controls', { deafened: true });
  await eventually('deafen mutes rendered remote audio', async () => {
    const stats = await cdp.test(pageB, 'stats');
    const outputs = await cdp.evaluate(pageB, '({count:document.querySelectorAll("audio").length,muted:[...document.querySelectorAll("audio")].every(a=>a.muted)})');
    return stats.controls.deafened === true && outputs.count > 0 && outputs.muted;
  });
  await cdp.test(pageA, 'controls', { mic: true });
  await cdp.test(pageB, 'controls', { deafened: false });
  checks.push('Mute disables the sender audio track; deafen mutes actual remote audio elements');

  await cdp.test(pageA, 'stopScreen');
  await eventually('screen stops without stopping camera or audio', async () => {
    const stats = await cdp.test(pageA, 'stats');
    return !liveTrack(stats, 'screen') && liveTrack(stats, 'camera') && stats.localTracks.some(track => track.kind === 'audio' && track.readyState === 'live');
  });
  checks.push('Screen capture stops independently while camera and audio remain live');

  // Stop the creator's Rust process while its browser still owns synthetic media:
  // this exercises server-loss safety as well as a community without its creator.
  await a.stop();
  await eventually('server loss releases all browser tracks', async () => {
    const stats = await cdp.test(pageA, 'stats');
    return stats.localTracks.length === 0 && !stats.call;
  }, 18000);
  checks.push('Closing the Rust node releases browser media even if the panel stays open');

  const c = startPeer('carol');
  await c.wait(state => loopback(state) && state.media_url, 'third local API and peer listener');
  c.send('nickname', { name: 'Никита' });
  const currentB = b.state;
  c.send('join', { invite: inviteFor(currentB.rooms[0], loopback(currentB)) });
  const sc = await c.wait(state => hasText(state, 'media fixture ready'), 'third peer history without creator');
  const pageC = await cdp.page(panelUrl(sc.media_url, room.id, voice));
  await cdp.ready(pageC);
  await configureP2P(pageC);
  await cdp.test(pageC, 'join', room.id, voice);
  await cdp.test(pageC, 'startSynthetic', { audio: true, camera: true, screen: true });
  let statsC;
  await eventually('late media join succeeds without the community creator', async () => {
    [statsB, statsC] = await Promise.all([cdp.test(pageB, 'stats'), cdp.test(pageC, 'stats')]);
    return received(statsB, sc.peer) && received(statsC, sb.peer);
  });
  metrics.afterCreatorExitB = summary(statsB); metrics.lateJoinC = summary(statsC);
  checks.push('A third Rust peer joins and exchanges WebRTC media through a replica while the creator is stopped');

  const d=startPeer('daria');
  await d.wait(state=>loopback(state)&&state.media_url,'fourth local peer listener');
  d.send('nickname',{name:'Дарья'});
  d.send('join',{invite:inviteFor(b.state.rooms[0],loopback(b.state))});
  const sd=await d.wait(state=>hasText(state,'media fixture ready'),'group mesh history');
  const pageD=await cdp.page(panelUrl(sd.media_url,room.id,voice));await cdp.ready(pageD);
  await configureP2P(pageD);
  await cdp.test(pageD,'join',room.id,voice);
  await cdp.test(pageD,'startSynthetic',{audio:true,camera:true,screen:true});
  let statsD;
  const activeClients = [b, c, d];
  const beforeMeshTunnel = activeClients.map(peer => tunnelCounters(peer));
  await eventually('three simultaneous participants receive both remote audio/video sources',async()=>{
    [statsB,statsC,statsD]=await Promise.all([cdp.test(pageB,'stats'),cdp.test(pageC,'stats'),cdp.test(pageD,'stats')]);
    metrics.threeWay={b:summary(statsB),c:summary(statsC),d:summary(statsD)};
    return received(statsB,sc.peer)&&received(statsB,sd.peer)&&received(statsC,sb.peer)&&received(statsC,sd.peer)&&received(statsD,sb.peer)&&received(statsD,sc.peer)
      && activeClients.every((peer, index) => sustainedTunnelFlow(beforeMeshTunnel[index], tunnelCounters(peer))
        && activeClients.filter(other => other !== peer).every(other => requireCircuitRoute(peer, other.state.peer)));
  });
  metrics.threeWayTunnel = activeClients.map((peer, index) => ({ name: peer.name,
    before: beforeMeshTunnel[index], after: tunnelCounters(peer), connectionRoutes: connectionRoutes(peer.state) }));
  checks.push('Three participants receive all six directed audio/camera/screen flows through local UDP proxies while relayed Rust routes and tunnel payload counters grow');
  await eventually('expired creator disappears without dropping live media peers', async () => {
    const stats = await cdp.test(pageB, 'stats');
    return stats.peers.length === 2 && received(stats, sc.peer) && received(stats, sd.peer);
  }, 20000);
  // Aspect-ratio and minimum height must not make cards overflow their grid cells.
  for (const width of [1440, 1000, 390]) {
    await cdp.send('Emulation.setDeviceMetricsOverride', { width, height: 1000, deviceScaleFactor: 1, mobile: false }, pageB);
    const fits = await cdp.evaluate(pageB, `(() => {
      const cards = [...document.querySelectorAll('.person-card')].map(node => node.getBoundingClientRect());
      const overlap = cards.some((a, i) => cards.slice(i + 1).some(b => Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1));
      return cards.length === 3 && !overlap && cards.every(a => a.width > 0 && a.height > 0 && a.left >= 0 && a.right <= innerWidth + 1);
    })()`);
    assert.equal(fits, true, `Participant cards must fit without overlapping at ${width}px`);
  }
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 1440, height: 1000, deviceScaleFactor: 1, mobile: false }, pageB);
  checks.push('Expired roster entries disappear; participant cards fit desktop and narrow windows without overlap');
  await cdp.screenshot(pageB, path.join(artifactRoot, 'volna-p2p-media.png'));
  await cdp.test(pageD,'leave');await d.stop();

  await cdp.test(pageC, 'stopCamera');
  await eventually('camera stops without stopping screen or audio', async () => {
    const stats = await cdp.test(pageC, 'stats');
    return !liveTrack(stats, 'camera') && liveTrack(stats, 'screen') && stats.localTracks.some(track => track.kind === 'audio' && track.readyState === 'live');
  });
  checks.push('Camera stops independently while screen and audio remain live');

  const takeover = await api(mediaAuth(sc.media_url), '/api/attach', { body: { client_id: randomUUID(), force: true } });
  assert.equal(takeover.status, 200, 'Explicit lease takeover must complete');
  await eventually('lease takeover releases former panel media', async () => {
    const stats = await cdp.test(pageC, 'stats');
    return !stats.call && stats.localTracks.length === 0;
  }, 18000);
  checks.push('Explicit client takeover terminates capture in the previous media panel');
  await cdp.test(pageB, 'leave');
  for (const page of [pageB, pageC]) {
    await eventually('leave releases every local media track', async () => {
      const stats = await cdp.test(page, 'stats');
      return !stats.call && stats.localTracks.length === 0 && stats.peers.every(peer => peer.connectionState === 'closed');
    });
  }
  checks.push('Explicit leave closes peer connections and releases all local tracks');
  await Promise.all([b.stop(), c.stop()]);
  await relay.stop();
  metrics.uncaughtPageExceptions = cdp.exceptions;
  assert.equal(cdp.exceptions, 0, 'Media pages must not raise uncaught JavaScript exceptions');
  assert.equal(await binaryDigest(), binarySha256, 'Tested binary must remain unchanged');
  return { status: 'PASS', platform: 'windows-x64', binarySha256, checks, metrics,
    scope: 'Loopback Circuit Relay, relay-only Rust peers, opaque UDP P2P tunnel, real RTCPeerConnection/SRTP and decoded generated media; no physical capture',
    realNatTested: false, mediaRoute: 'p2p', configuredIceServers: 0,
    screenshot: path.join(artifactRoot, 'volna-p2p-media.png'),
    notTested: ['Physical microphone/camera/screen picker', 'Physical WAN/NAT/CGNAT traversal', 'Long-duration congestion and large-room load'],
  };
}

let failure;
try {
  const result = await main();
  await writeFile(path.join(artifactRoot, 'result.json'), JSON.stringify(result, null, 2));
  console.log(JSON.stringify({ status: result.status, checks: result.checks, evidence: path.join(artifactRoot, 'result.json'), screenshot: result.screenshot }, null, 2));
} catch (error) {
  failure = error;
  const result = { status: 'FAIL', binarySha256, error: safeError(error), completedChecks: checks, metrics,
    scope: 'Loopback P2P tunnel with generated media and new test profiles; no keys, SDP or token URLs included', realNatTested: false };
  await writeFile(path.join(artifactRoot, 'result.json'), JSON.stringify(result, null, 2));
  console.error(JSON.stringify({ status: 'FAIL', error: result.error, evidence: path.join(artifactRoot, 'result.json') }, null, 2));
} finally {
  if (cdp) { try { await cdp.send('Browser.close'); } catch { /* Closing destroys its CDP connection. */ } }
  if (edge && edge.exitCode === null) {
    await Promise.race([edgeClosed, sleep(5000)]);
    if (edge.exitCode === null && Number.isInteger(edge.pid)) {
      // Only the root PID returned by our own spawn and its owned child tree.
      const kill = spawn('taskkill.exe', ['/PID', String(edge.pid), '/T', '/F'], { windowsHide: true, stdio: 'ignore' });
      await new Promise(resolve => { kill.once('close', resolve); kill.once('error', resolve); });
    }
  }
  await Promise.allSettled(peers.map(peer => peer.kill()));
}
if (failure) process.exitCode = 1;
