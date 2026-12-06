/**
 * Original automatic invitation and default P2P media over automatic transport.
 * Media sources are generated sine audio and two animated canvas tracks. This
 * script never requests a microphone, camera, desktop, existing browser profile,
 * or existing browser. Public scopes contact public discovery/relay services.
 * Test profiles and screenshots stay under artifacts/UUID.
 *
 * No physical two-computer NAT/CGNAT result is implied by this single-host test.
 * No manual address, relay node, network configuration or invite rewriting.
 * Usage: node scripts/auto_invite_smoke.mjs --exe ABSOLUTE_VOLNA_EXE
 * Optional: --edge ABSOLUTE_EDGE_EXE --project-root ABSOLUTE_PROJECT_ROOT
 */
import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import { createHash, randomUUID } from 'node:crypto';
import { readFile, writeFile, mkdir, access } from 'node:fs/promises';
import { request as httpRequest } from 'node:http';
import path from 'node:path';
import { createInterface } from 'node:readline';
import { fileURLToPath } from 'node:url';
import { networkInterfaces } from 'node:os';

const options = Object.create(null);
for (let i = 2; i < process.argv.length; i += 2) {
  const key = process.argv[i];
  if (!['--exe', '--edge', '--project-root', '--scope'].includes(key) || !process.argv[i + 1]) {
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
const artifactRoot = path.join(projectRoot, 'artifacts', `auto-invite-media-${randomUUID()}`);
await mkdir(artifactRoot, { recursive: true });
const secrets = new Set();
function rememberSecrets(...values) { for (const value of values) if (value && secrets.size < 32) secrets.add(value); }
const networkScope = options['--scope'] ?? 'local';
assert(['local','public','public-relay'].includes(networkScope));
const expectedMode = networkScope === 'local' ? 'local' : 'public';
const expectedPath = networkScope === 'local' ? 'direct' : networkScope === 'public-relay' ? 'relay' : null;
const peers = [];
const actualLocalIpv4 = new Set(['127.0.0.1', ...Object.values(networkInterfaces()).flat()
  .filter(info => info?.family === 'IPv4').map(info => info.address)]);
const checks = [];
const metrics = {};
const endpointByPeer = new Map();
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
  constructor(name) {
    this.name = name;
    this.state = null;
    this.exitCode = null;
    this.exited = false;
    this.notice = '';
    this.routeViolation = null;
    this.listeners = new Set();
    const testEnv = { ...process.env };
    delete testEnv.VOLNA_TRACE;
    this.operations = [];
    this.process = spawn(executable, ['--headless', '--script', '--data-dir', path.join(artifactRoot, name), ...(networkScope === 'local' ? ['--auto-network','local'] : networkScope === 'public-relay' ? ['--auto-relay-only'] : []), '--no-mdns'], {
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
        if (event.peer && event.network?.auto_endpoint) {
          endpointByPeer.set(event.peer, event.network.auto_endpoint);
          for (const peer of peers) inspectRoutes(peer);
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
    assert(['create', 'join', 'send', 'nickname', 'quit', 'refresh', 'theme'].includes(op), 'Manual network controls are forbidden in this test');
    assert(!this.exited, `${this.name}: process exited`);
    this.operations.push(op);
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
    if (this.exited) { assert.equal(this.exitCode, 0, `${this.name}: nonzero shutdown`); return; }
    this.send('quit');
    const graceful = await Promise.race([this.closed.then(() => true), sleep(8000).then(() => false)]);
    if (!graceful) { this.process.kill(); await Promise.race([this.closed, sleep(5000)]); throw new Error(`${this.name}: graceful shutdown timed out`); }
    assert.equal(this.exitCode, 0, `${this.name}: nonzero shutdown`);
  }
  async kill() {
    if (!this.exited) { this.process.kill(); await Promise.race([this.closed, sleep(5000)]); }
  }
}

function connectionRoutes(state) { return state?.connection_routes ?? state?.network?.connection_routes; }
function inspectRoutes(peer) {
  for (const route of connectionRoutes(peer.state) ?? []) {
    const expectedEndpoint = endpointByPeer.get(route.peer);
    if (expectedEndpoint && !(route.transport === 'automatic'
      && String(route.address ?? '').startsWith('iroh:' + expectedEndpoint + ' / '))) {
      peer.routeViolation = `${peer.name}: connection bypassed the pinned automatic endpoint`;
    }
    if (expectedEndpoint && expectedPath && ['direct', 'relay', 'mixed'].includes(route.path)
      && (route.path !== expectedPath || route.relayed !== (expectedPath === 'relay'))) {
      // Sticky: returning to the expected route cannot erase an earlier bypass.
      peer.routeViolation = `${peer.name}: observed an established ${route.path} path while requiring ${expectedPath}`;
    }
  }
}
function requireAutomaticRoute(peer, target) {
  const routes = connectionRoutes(peer.state);
  assert(Array.isArray(routes), 'Headless state must expose active connection_routes');
  inspectRoutes(peer);
  assert(!peer.routeViolation, peer.routeViolation);
  return routes.some(route => route.peer === target && route.transport === 'automatic'
    && String(route.address ?? '').startsWith('iroh:' + endpointByPeer.get(target) + ' / ')
    && (expectedPath ? route.path === expectedPath && route.relayed === (expectedPath === 'relay') : ['direct','relay','mixed'].includes(route.path)));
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
function startPeer(name) { const peer = new Peer(name); peers.push(peer); return peer; }
function messages(state) { return state.rooms.flatMap(room => room.messages.flatMap(channel => channel.items)); }
function hasText(state, text) { return messages(state).some(message => message.text === text); }
function autoReady(state) {
  assert.deepEqual(state.network?.relays ?? [], [], 'No relay nodes may be configured by this test');
  assert.equal(state.network?.auto_mode, expectedMode, 'Unexpected automatic transport scope');
  return state.network?.auto_enabled === true && state.network?.auto_ready === true
    && /^[0-9a-f]{64}$/i.test(state.network?.auto_endpoint ?? '');
}
function originalInvite(room) {
  assert(typeof room.invite === 'string' && Buffer.byteLength(room.invite) > 0 && Buffer.byteLength(room.invite) <= 16384, 'Invalid original invitation size');
  rememberSecrets(room.invite);
  return room.invite;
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
    // On Windows the launcher can exit0 while its UUID-profile browser starts.
    if (edge.exitCode !== null && edge.exitCode !== 0) throw new Error('Isolated Edge exited before CDP was ready');
    return null;
  }, 20000);
  cdp = await CDP.connect(endpoint);
}

function received(stats, remotePeer) {
  if (stats.media_route !== 'p2p' || stats.ice_serversCount !== 0) return null;
  return stats.peers?.find(peer => peer.peer === remotePeer && peer.connectionState === 'connected'
    && peer.inboundAudioPackets > 5 && peer.inboundAudioBytes > 0 && peer.inboundVideoPackets > 5
    && peer.pcConfiguration?.iceServersCount === 0 && peer.pcConfiguration?.iceTransportPolicy === 'all'
    && actualLocalIpv4.has(peer.selectedPair?.remoteAddress) && peer.selectedPair?.remoteProtocol === 'udp'
    && ['camera', 'screen'].every(source => peer.videos?.some(video => video.source === source && video.width > 0 && video.height > 0
      && video.readyState >= 2 && video.trackState === 'live')));
}
async function assertDefaultP2P(page) {
  const stats = await cdp.test(page, 'stats');
  assert.equal(stats.media_route, 'p2p', 'Default media route must be P2P without manual configuration');
  assert.equal(stats.ice_serversCount, 0, 'Default P2P media must not configure STUN/TURN servers');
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
  const a = startPeer('alice');
  await a.wait(state => autoReady(state) && state.media_url, 'automatic local endpoint and media API', 20000);
  a.send('create', { name: 'Автоматическое приглашение · медиа' });
  const sa = await a.wait(state => autoReady(state) && state.rooms[0]?.channels.length === 3 && state.rooms[0]?.invite,
    'fresh original invitation', 20000);
  const room = sa.rooms[0];
  const voice = room.channels.find(channel => channel.kind === 'Voice').id;
  const text = room.channels.find(channel => channel.kind === 'Text').id;
  const invite = originalInvite(room);
  a.send('send', { room: room.id, channel: text, text: 'automatic media fixture ready' });
  await a.wait(state => hasText(state, 'automatic media fixture ready'), 'local fixture persistence');
  const b = startPeer('bob');
  await b.wait(state => autoReady(state) && state.media_url, 'second automatic local endpoint', 20000);
  b.send('join', { invite });
  const sb = await b.wait(state => hasText(state, 'automatic media fixture ready')
    && state.rooms.find(item => item.id === room.id)?.connection?.phase === 'ready'
    && state.rooms.find(item => item.id === room.id)?.connection?.can_call === true,
    'original invitation and encrypted history', 20000);
  assert.notEqual(sa.peer, sb.peer, 'Profiles must have different identities');
  assert.notEqual(sa.network.auto_endpoint, sb.network.auto_endpoint, 'Automatic endpoints must have different identities');
  await Promise.all([
    a.wait(() => requireAutomaticRoute(a, sb.peer), 'Alice automatic local route', 20000),
    b.wait(() => requireAutomaticRoute(b, sa.peer), 'Bob automatic local route', 20000),
  ]);
  b.send('send', { room: room.id, channel: text, text: 'automatic media reply' });
  await a.wait(state => hasText(state, 'automatic media reply'), 'bidirectional automatic chat');
  metrics.originalInvite = { sha256: createHash('sha256').update(invite).digest('hex').toUpperCase(),
    utf8Bytes: Buffer.byteLength(invite), transferredUnchanged: true };
  metrics.automatic = { aliceEndpoint: sa.network.auto_endpoint, bobEndpoint: sb.network.auto_endpoint,
    aliceRoutes: connectionRoutes(a.state), bobRoutes: connectionRoutes(b.state),
    aliceConnection: a.state.rooms.find(item => item.id === room.id)?.connection,
    bobConnection: b.state.rooms.find(item => item.id === room.id)?.connection };
  checks.push(`An unchanged original room invitation connects two fresh identities over pinned automatic routes (${networkScope}) and synchronizes chat`);

  const authA = mediaAuth(sa.media_url);
  await apiBoundaries(authA);
  await startBrowser();
  const pageA = await cdp.page(panelUrl(sa.media_url, room.id, voice));
  const pageB = await cdp.page(panelUrl(sb.media_url, room.id, voice));
  await Promise.all([cdp.ready(pageA), cdp.ready(pageB)]);
  await Promise.all([assertDefaultP2P(pageA), assertDefaultP2P(pageB)]);
  assert.equal((await cdp.test(pageA, 'stats')).localTracks.length, 0, 'Page load must not capture media');
  assert.equal((await cdp.test(pageB, 'stats')).localTracks.length, 0, 'Page load must not capture media');
  const conflict = await api(authA, '/api/attach', { body: { client_id: randomUUID(), force: false } });
  assert.equal(conflict.status, 409, 'A second page cannot silently take over capture');
  checks.push('Default media route is P2P with no ICE servers, no capture on page load, and exclusive panel ownership');

  await Promise.all([cdp.test(pageA, 'join', room.id, voice), cdp.test(pageB, 'join', room.id, voice)]);
  await Promise.all([cdp.test(pageA, 'startSynthetic', { audio: true, camera: true, screen: true }),
    cdp.test(pageB, 'startSynthetic', { audio: true, camera: true, screen: true })]);
  let statsA, statsB;
  await eventually('bidirectional synthetic audio and simultaneous decoded camera/screen RTP', async () => {
    [statsA, statsB] = await Promise.all([cdp.test(pageA, 'stats'), cdp.test(pageB, 'stats')]);
    metrics.lastAlice = summary(statsA); metrics.lastBob = summary(statsB);
    return received(statsA, sb.peer) && received(statsB, sa.peer);
  });
  const beforeTunnelA = tunnelCounters(a), beforeTunnelB = tunnelCounters(b);
  const beforeRtpA = received(statsA, sb.peer), beforeRtpB = received(statsB, sa.peer);
  await eventually('sustained opaque payload and RTP growth over the automatic transport', async () => {
    [statsA, statsB] = await Promise.all([cdp.test(pageA, 'stats'), cdp.test(pageB, 'stats')]);
    const rtpA = received(statsA, sb.peer), rtpB = received(statsB, sa.peer);
    return requireAutomaticRoute(a, sb.peer) && requireAutomaticRoute(b, sa.peer)
      && sustainedTunnelFlow(beforeTunnelA, tunnelCounters(a)) && sustainedTunnelFlow(beforeTunnelB, tunnelCounters(b))
      && rtpA && rtpB && rtpA.inboundAudioPackets > beforeRtpA.inboundAudioPackets + 3
      && rtpB.inboundAudioPackets > beforeRtpB.inboundAudioPackets + 3
      && rtpA.inboundVideoPackets > beforeRtpA.inboundVideoPackets + 3
      && rtpB.inboundVideoPackets > beforeRtpB.inboundVideoPackets + 3;
  });
  metrics.media = { alice: summary(statsA), bob: summary(statsB) };
  metrics.tunnelFlow = { beforeAlice: beforeTunnelA, beforeBob: beforeTunnelB,
    afterAlice: tunnelCounters(a), afterBob: tunnelCounters(b) };
  checks.push('Real audio/camera/screen RTP decodes bidirectionally through owned local UDP proxies while automatic-route tunnel counters grow by more than 8192 payload bytes in both directions');
  assert.equal(cdp.exceptions, 0, 'Media panel must have no uncaught script exceptions');
  const screenshot = path.join(artifactRoot, 'volna-auto-invite-media.png');
  await cdp.screenshot(pageB, screenshot);
  assert.equal(await cdp.evaluate(pageB, 'document.documentElement.dataset.theme'), 'signal');
  const preThemeStats = await cdp.test(pageB, 'stats');
  const preThemeSession = preThemeStats.call?.session;
  let preThemeReceived = received(preThemeStats, sa.peer);
  assert(preThemeSession && preThemeStats.localTracks.length === 3 && preThemeReceived);
  const themeMediaContinues = async () => {
    const current = await cdp.test(pageB, 'stats');
    const receiving = received(current, sa.peer);
    return current.call?.session === preThemeSession && current.localTracks.length === 3
      && current.localTracks.every(track => track.readyState === 'live') && receiving
      && receiving.inboundAudioPackets > preThemeReceived.inboundAudioPackets
      && receiving.inboundVideoPackets > preThemeReceived.inboundVideoPackets;
  };
  b.send('theme', { theme: 'daylight' });
  await b.wait(s => s.theme === 'daylight', 'applied Daylight preference');
  await eventually('media panel follows native theme without leaving call', () => cdp.evaluate(pageB, "document.documentElement.dataset.theme === 'daylight'"));
  const daylightScreenshot = path.join(artifactRoot, 'volna-media-daylight.png');
  await cdp.screenshot(pageB, daylightScreenshot);
  await eventually('Daylight preserves call session, all three live sources and increasing RTP', themeMediaContinues);
  preThemeReceived = received(await cdp.test(pageB, 'stats'), sa.peer);
  assert(preThemeReceived, 'RTP must be live before the second theme switch');
  b.send('theme', { theme: 'signal' });
  await b.wait(s => s.theme === 'signal', 'applied Signal preference');
  await eventually('media panel returns to Signal', () => cdp.evaluate(pageB, "document.documentElement.dataset.theme === 'signal'"));
  await eventually('Signal preserves call session, all three live sources and increasing RTP', themeMediaContinues);
  await cdp.send('Emulation.setDeviceMetricsOverride', { width: 390, height: 844, deviceScaleFactor: 1, mobile: false }, pageB);
  assert.equal(await cdp.evaluate(pageB, 'document.documentElement.scrollWidth > window.innerWidth + 1'), false, 'Narrow media panel overflows');
  assert.equal(await cdp.evaluate(pageB, "getComputedStyle(document.querySelector('.sidebar-settings')).display !== 'none'"), true, 'Device settings must remain reachable at 390px');
  await cdp.screenshot(pageB, path.join(artifactRoot, 'volna-media-narrow.png'));
  metrics.themeSync = {signal: true, daylight: true, returned: true, narrowOverflow: false, daylightScreenshot};
  checks.push('Media panel follows persisted native Signal/Daylight preference during active call and fits 390px width');

  // 0.5 real room layouts: presentation never starts/stops a source.
  await cdp.send('Emulation.setDeviceMetricsOverride',{width:1440,height:1000,deviceScaleFactor:1,mobile:false},pageB);
  await Promise.all([cdp.test(pageA,'stopScreen'),cdp.test(pageB,'stopScreen')]);
  await eventually('screen area closes only after both real screen tracks stop',()=>cdp.evaluate(pageB,"document.getElementById('screen-section').hidden"));
  const layoutSession=(await cdp.test(pageB,'stats')).call.session;
  for(const layout of ['video','voice','auto']){
    await cdp.evaluate(pageB,"document.querySelector('[data-call-layout=\""+layout+"\"]').click()");
    const snap=await cdp.test(pageB,'stats');
    assert.equal(snap.call.session,layoutSession);assert.equal(snap.localTracks.length,2);
    if(layout!=='auto')assert.equal(await cdp.evaluate(pageB,"document.getElementById('call-workspace').dataset.layout"),layout);
  }
  await cdp.evaluate(pageB,"document.querySelector('[data-call-layout=video]').click()");
  await cdp.screenshot(pageB,path.join(artifactRoot,'windows-video-signal.png'));
  b.send('theme',{theme:'daylight'});await eventually('layout Daylight',()=>cdp.evaluate(pageB,"document.documentElement.dataset.theme==='daylight'"));
  await cdp.screenshot(pageB,path.join(artifactRoot,'windows-video-daylight.png'));
  await Promise.all([cdp.test(pageA,'stopCamera'),cdp.test(pageB,'stopCamera')]);
  await cdp.evaluate(pageB,"document.querySelector('[data-call-layout=auto]').click()");
  await eventually('automatic voice-only view from actual camera/screen state',()=>cdp.evaluate(pageB,"document.getElementById('call-workspace').dataset.layout==='voice'"));
  await cdp.screenshot(pageB,path.join(artifactRoot,'windows-voice-daylight.png'));
  b.send('theme',{theme:'signal'});await eventually('voice Signal',()=>cdp.evaluate(pageB,"document.documentElement.dataset.theme==='signal'"));
  await cdp.screenshot(pageB,path.join(artifactRoot,'windows-voice-signal.png'));
  for(const width of [1440,1000,390]){
    await cdp.send('Emulation.setDeviceMetricsOverride',{width,height:1000,deviceScaleFactor:1,mobile:false},pageB);
    assert.equal(await cdp.evaluate(pageB,'document.documentElement.scrollWidth>innerWidth+1'),false);
  }
  await Promise.all([cdp.test(pageA,'controls',{mic:false}),cdp.test(pageB,'controls',{mic:false})]);
  // Consent/RTCP keeps the real endpoint fresh across the30s native idle bound.
  for(let idle=0;idle<7;idle++){
    await sleep(5000);
    const muted=await cdp.test(pageB,'stats');assert.equal(muted.call?.session,layoutSession);assert.equal(muted.localTracks.length,1);
  }
  const idleBaseline=(await cdp.test(pageB,'stats')).peers.find(p=>p.peer===sa.peer)?.inboundAudioPackets||0;
  await Promise.all([cdp.test(pageA,'controls',{mic:true}),cdp.test(pageB,'controls',{mic:true})]);
  await eventually('audio resumes after35seconds without video/screen and with muted mics',async()=>{
    const now=await cdp.test(pageB,'stats');return now.call?.session===layoutSession&&now.peers.some(p=>p.peer===sa.peer&&p.inboundAudioPackets>idleBaseline+3);
  });
  await cdp.evaluate(pageB,"document.getElementById('leave-button').focus();document.getElementById('leave-button').click()");
  await eventually('focused Leave returns to enabled Join',()=>cdp.evaluate(pageB,"!window.volnaTest.snapshot().call&&document.activeElement.id==='join-button'"));
  metrics.roomLayouts={video:true,voice:true,bothThemes:true,sourcePreservingSwitch:true,mutedIdleSeconds:35,audioResumed:true,focusedLeave:true};
  checks.push('Live video grid/voice avatars in both themes preserve tracks across view switches;35s muted idle resumes audio and focused Leave returns to Join');

  await Promise.all([cdp.test(pageA, 'leave'), cdp.test(pageB, 'leave')]);
  for (const page of [pageA, pageB]) {
    await eventually('leave closes every peer connection and releases all generated tracks', async () => {
      const stats = await cdp.test(page, 'stats');
      return !stats.call && stats.localTracks.length === 0 && stats.peers.every(peer => peer.connectionState === 'closed')
        && stats.lastStoppedTracks?.length >= 3 && stats.lastStoppedTracks.every(track => track.readyState === 'ended');
    });
  }
  checks.push('Explicit leave closes peer connections and stops every generated track');
  await Promise.all([a.stop(), b.stop()]);
  metrics.uncaughtPageExceptions = cdp.exceptions;
  assert.equal(cdp.exceptions, 0, 'Media pages must not raise uncaught JavaScript exceptions');
  assert.equal(await binaryDigest(), binarySha256, 'Tested binary must remain unchanged');
  return { status: 'PASS', binarySha256, platform: 'windows-x64', checks, metrics, screenshot,
    commands: peers.map(peer => peer.operations), transportMode: expectedMode,
    scope: 'Original automatic invitation, scope=' + networkScope + ', default P2P tunnel and real decoded synthetic WebRTC media',
    realNatTested: false, publicMode: networkScope !== 'local', networkScope, publicRelayPathTested: networkScope === 'public-relay',
    strictRouteMonitoring: true,
    notTested: ['Physical two-computer WAN/NAT/CGNAT', 'Physical microphone/camera/screen picker',
      'Warm restarts (separate auto_invite_smoke.py scenario)', 'Long-duration congestion and large-room load'] };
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
