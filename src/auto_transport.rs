//! Optional Iroh 1.6 carrier for the existing authenticated libp2p TCP transport.
//!
//! `Disabled` constructs no endpoint. `Local` binds only 127.0.0.1 and installs
//! neither relay nor address lookup. Calling `Public` is an explicit external
//! networking action: N0 relays and DNS/PKARR publish/resolve endpoint addresses.
//! This module never publishes room IDs, room keys, invitations, or history.
//!
//! Gate integration is mandatory: on a native inbound loopback TCP connection,
//! compare its source port in `expected_inbound` with the Noise-authenticated
//! PeerId before allowing application handlers. On outbound connections the
//! Multiaddr returned by `dial` pins that same PeerId in the Noise handshake.

use std::{
    collections::{BTreeMap, HashMap},
    net::{IpAddr, Ipv4Addr},
    sync::{Arc, RwLock, atomic::{AtomicU16, Ordering}},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, RelayProtocolVersion,
    SecretKey, TransportAddr, Watcher, endpoint::{Connection, NetReportConfig,
    QuicTransportConfig, RecvStream, SendStream, VarInt, presets}};
use libp2p::{Multiaddr, PeerId, identity};
use serde::{Deserialize, Serialize};
use subtle::ConstantTimeEq;
use tokio::{
    io::{self, AsyncWriteExt},
    net::{TcpListener, TcpSocket, TcpStream},
    sync::{Semaphore, mpsc, watch},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

pub const ALPN: &[u8] = b"volna/native-tcp/1";
const MAX_CONNECTIONS: usize = 32;
const MAX_HINT_BYTES: usize = 8192;
const MAX_HINT_ADDRS: usize = 16;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

pub type ExpectedInbound = Arc<RwLock<HashMap<u16, PeerId>>>;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoMode {
    #[default]
    Disabled,
    Local,
    Public,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AutoHint {
    pub peer: String,
    pub endpoint: EndpointAddr,
}

/// Node identity and native Noise identity use the same Ed25519 public key.
pub fn peer_for_endpoint(endpoint: EndpointId) -> Result<PeerId> {
    let public = identity::ed25519::PublicKey::try_from_bytes(endpoint.as_bytes())
        .context("Неверный открытый ключ автоматического подключения")?;
    Ok(identity::PublicKey::from(public).to_peer_id())
}

/// Structural validation has no DNS lookups and no networking side effects.
/// The literal 127.0.0.1 HTTP exception is only usable by local custom tests;
/// Public mode applies an additional check that rejects it before connecting.
pub fn validate_hint(hint: &AutoHint) -> Result<()> {
    let peer: PeerId = hint.peer.parse().context("Неверный PeerId контакта")?;
    ensure!(peer_for_endpoint(hint.endpoint.id)? == peer, "EndpointId не соответствует PeerId");
    ensure!(hint.endpoint.addrs.len() <= MAX_HINT_ADDRS, "Слишком много адресов контакта");
    ensure!(serde_json::to_vec(hint)?.len() <= MAX_HINT_BYTES, "Слишком большой контакт");
    for address in &hint.endpoint.addrs {
        match address {
            TransportAddr::Ip(address) => {
                ensure!(address.port() != 0 && !address.ip().is_unspecified()
                    && !address.ip().is_multicast(), "Неверный UDP адрес контакта");
            }
            TransportAddr::Relay(url) => validate_relay_url(url)?,
            _ => bail!("Неподдерживаемый тип адреса контакта"),
        }
    }
    Ok(())
}

impl AutoHint {
    pub fn from_json(text: &str) -> Result<Self> {
        ensure!(text.len() <= MAX_HINT_BYTES, "Слишком большой контакт");
        let hint: Self = serde_json::from_str(text).context("Неверный контакт")?;
        validate_hint(&hint)?;
        Ok(hint)
    }
}

fn validate_relay_url(url: &iroh::RelayUrl) -> Result<()> {
    ensure!(url.as_str().len() <= 512 && url.username().is_empty()
        && url.password().is_none() && url.query().is_none() && url.fragment().is_none(),
        "Недопустимые поля URL узла");
    let host = url.host_str().context("Нет имени узла")?;
    let literal = host.trim_matches(['[', ']']).parse::<IpAddr>().ok();
    let local_test = literal == Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    ensure!(url.scheme() == "https" || (local_test && url.scheme() == "http"),
        "Узел требует HTTPS");
    ensure!(url.port_or_known_default().is_some_and(|p| p != 0), "Неверный порт узла");
    if let Some(ip) = literal {
        ensure!(local_test || is_public_literal(ip), "Приватный IP узла не разрешён");
    } else {
        let host = host.trim_end_matches('.');
        ensure!(host.len() <= 253 && host.contains('.')
            && !host.eq_ignore_ascii_case("localhost")
            && !host.to_ascii_lowercase().ends_with(".localhost")
            && !host.to_ascii_lowercase().ends_with(".local")
            && host.split('.').all(|label| !label.is_empty() && label.len() <= 63
                && !label.starts_with('-') && !label.ends_with('-')
                && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')),
            "Неверное имя узла");
    }
    Ok(())
}

fn is_public_literal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !ip.is_private() && !ip.is_loopback() && !ip.is_link_local()
            && !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast()
            && !ip.is_documentation() && ip.octets()[0] != 0 && ip.octets()[0] < 240
            && !(ip.octets()[0] == 100 && (64..=127).contains(&ip.octets()[1])),
        IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() { return is_public_literal(IpAddr::V4(v4)); }
            !ip.is_loopback() && !ip.is_unspecified() && !ip.is_multicast()
                && (ip.segments()[0] & 0xfe00) != 0xfc00
                && (ip.segments()[0] & 0xffc0) != 0xfe80
                && !(ip.segments()[0] == 0x2001 && ip.segments()[1] == 0x0db8)
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AutoRoute {
    Direct { address: String },
    Relayed { relay: String },
    Unknown,
    Closed,
}

#[derive(Clone, Debug)]
pub enum AutoEvent {
    Ready(AutoHint),
    RouteUpdate { peer: String, connection: usize, route: AutoRoute },
    Failure { peer: Option<String>, message: String },
}

#[derive(Clone)]
enum Policy {
    Local,
    Public,
    Custom { relays: Vec<iroh::RelayUrl>, local_only: bool },
}

impl Policy {
    fn check(&self, hint: &AutoHint) -> Result<()> {
        validate_hint(hint)?;
        for address in &hint.endpoint.addrs {
            match (self, address) {
                (Self::Local, TransportAddr::Ip(ip)) => ensure!(ip.ip().is_loopback(), "Local допускает только loopback"),
                (Self::Local, _) => bail!("Local не подключается к узлам relay"),
                (Self::Public, TransportAddr::Relay(url)) => {
                    ensure!(url.scheme() == "https" && !relay_is_loopback(url), "Публичный relay требует внешний HTTPS адрес");
                }
                (Self::Custom { relays, .. }, TransportAddr::Relay(url)) => ensure!(relays.contains(url), "Узел не входит в явную конфигурацию"),
                (Self::Custom { local_only: true, .. }, TransportAddr::Ip(ip)) => ensure!(ip.ip().is_loopback(), "Локальный тест допускает только loopback"),
                _ => {}
            }
        }
        if matches!(self, Self::Local) { ensure!(!hint.endpoint.addrs.is_empty(), "Нет локального адреса контакта"); }
        Ok(())
    }
}

fn relay_is_loopback(url: &iroh::RelayUrl) -> bool {
    url.host_str().and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|ip| ip.is_loopback())
}

#[derive(Clone)]
struct Shared {
    endpoint: Endpoint,
    policy: Policy,
    native_port: Arc<AtomicU16>,
    expected: ExpectedInbound,
    access: Arc<RwLock<Vec<[u8; 32]>>>,
    permits: Arc<Semaphore>,
    events: mpsc::Sender<AutoEvent>,
}

struct Proxy {
    address: Multiaddr,
    target: Arc<RwLock<ProxyTarget>>,
    task: JoinHandle<()>,
}

// Contains a derived admission token. Deliberately no Debug or Serialize.
struct ProxyTarget { hint: AutoHint, token: [u8; 32] }

pub struct AutoTransport {
    shared: Option<Shared>,
    pub expected_inbound: ExpectedInbound,
    pub events: mpsc::Receiver<AutoEvent>,
    hint: watch::Receiver<Option<AutoHint>>,
    tasks: Vec<JoinHandle<()>>,
    proxies: BTreeMap<PeerId, Proxy>,
}

impl AutoTransport {
    /// Must be called from the application's Tokio runtime. Public is never implicit.
    pub async fn spawn(key: &identity::Keypair, mode: AutoMode) -> Result<Self> {
        match mode {
            AutoMode::Disabled => Ok(Self::disabled()),
            AutoMode::Local => Self::spawn_inner(key, Policy::Local).await,
            AutoMode::Public => Self::spawn_inner(key, Policy::Public).await,
        }
    }

    /// Explicit diagnostic mode: public N0 addressing and encrypted relays,
    /// with all native direct IP/UDP transports removed before binding.
    pub async fn spawn_public_relay_only(key: &identity::Keypair) -> Result<Self> {
        Self::spawn_inner_options(key, Policy::Public, true).await
    }

    /// Explicit operator/test relay configuration, without N0 DNS/PKARR lookup.
    /// A loopback-only list also binds the QUIC endpoint to loopback only.
    pub async fn spawn_custom(key: &identity::Keypair, relays: Vec<String>) -> Result<Self> {
        ensure!(!relays.is_empty() && relays.len() <= 4, "Нужно от1 до4 явных relay узлов");
        let relays: Vec<iroh::RelayUrl> = relays.iter().map(|value| {
            let url: iroh::RelayUrl = value.parse().context("Неверный URL узла")?;
            validate_relay_url(&url)?;
            Ok(url)
        }).collect::<Result<_>>()?;
        let local_only = relays.iter().all(relay_is_loopback);
        Self::spawn_inner(key, Policy::Custom { relays, local_only }).await
    }

    fn disabled() -> Self {
        let (_, events) = mpsc::channel(64);
        let (_, hint) = watch::channel(None);
        Self { shared: None, expected_inbound: Arc::new(RwLock::new(HashMap::new())),
            events, hint, tasks: vec![], proxies: BTreeMap::new() }
    }

    async fn spawn_inner(key: &identity::Keypair, policy: Policy) -> Result<Self> {
        Self::spawn_inner_options(key, policy, false).await
    }

    async fn spawn_inner_options(key: &identity::Keypair, policy: Policy, relay_only: bool) -> Result<Self> {
        let ed = key.clone().try_into_ed25519().context("Автоподключение требует существующий Ed25519 профиль")?;
        let secret = ed.secret();
        let seed: &[u8; 32] = secret.as_ref().try_into().context("Неверная длина Ed25519 seed")?;
        let secret = SecretKey::from_bytes(seed);
        ensure!(peer_for_endpoint(secret.public())? == key.public().to_peer_id(), "Ключи транспорта не совпадают");
        let mut builder = match &policy {
            Policy::Public => Endpoint::builder(presets::N0).relay_mode(RelayMode::Default),
            Policy::Local => Endpoint::builder(presets::Minimal)
                .relay_mode(RelayMode::Disabled).clear_address_lookup().clear_ip_transports()
                .bind_addr((Ipv4Addr::LOCALHOST, 0))?,
            Policy::Custom { relays, local_only } => {
                let mut builder = Endpoint::builder(presets::Minimal)
                    .clear_address_lookup().relay_mode(RelayMode::custom(relays.clone()));
                if *local_only { builder = builder.clear_ip_transports().bind_addr((Ipv4Addr::LOCALHOST, 0))?; }
                builder
            }
        };
        if relay_only { builder = builder.clear_ip_transports(); }
        if !matches!(&policy, Policy::Public) { builder = builder.net_report_config(NetReportConfig::minimal()); }
        let transport = QuicTransportConfig::builder()
            .max_concurrent_bidi_streams(VarInt::from_u32(1))
            .max_concurrent_uni_streams(VarInt::from_u32(0))
            .stream_receive_window(VarInt::from_u32(256 * 1024))
            .receive_window(VarInt::from_u32(256 * 1024))
            .send_window(256 * 1024).build();
        let endpoint = builder.secret_key(secret).alpns(vec![ALPN.to_vec()])
            .min_relay_protocol_version(RelayProtocolVersion::V3)
            .transport_config(transport).bind().await.context("Не удалось открыть автоматический транспорт")?;
        let (events_tx, events) = mpsc::channel(64);
        let (hint_tx, hint) = watch::channel(None);
        let expected = Arc::new(RwLock::new(HashMap::new()));
        let shared = Shared { endpoint, policy, native_port: Arc::new(AtomicU16::new(0)),
            expected: expected.clone(), access: Arc::new(RwLock::new(vec![])),
            permits: Arc::new(Semaphore::new(MAX_CONNECTIONS)), events: events_tx };
        let accept_shared = shared.clone();
        let accept = tokio::spawn(async move { accept_connections(accept_shared).await; });
        let watch_shared = shared.clone();
        let addresses = tokio::spawn(async move {
            let local = matches!(&watch_shared.policy, Policy::Local);
            let online = watch_shared.endpoint.online();
            let notice = tokio::time::sleep(HANDSHAKE_TIMEOUT);
            tokio::pin!(online, notice);
            let mut online_observed = local;
            let mut notice_sent = local;
            let mut addresses = watch_shared.endpoint.watch_addr().stream();
            let mut relays = watch_shared.endpoint.home_relay_status().stream();
            let mut relays_open = true;
            loop {
                let endpoint = tokio::select! {
                    address = addresses.next() => {
                        let Some(address) = address else { break; };
                        address
                    }
                    _ = &mut online, if !online_observed => {
                        online_observed = true;
                        // The address can be unchanged when its relay handshake
                        // completes. Re-evaluate that same address immediately.
                        watch_shared.endpoint.addr()
                    }
                    status = relays.next(), if !local && relays_open => {
                        if status.is_none() { relays_open = false; continue; }
                        watch_shared.endpoint.addr()
                    }
                    _ = &mut notice, if !notice_sent => {
                        notice_sent = true;
                        if hint_tx.borrow().is_none() {
                            failure(&watch_shared, None, "Ожидаю публичный IP или подключение relay");
                        }
                        continue;
                    }
                };
                let connected: Vec<_> = watch_shared.endpoint.home_relay_status().get()
                    .into_iter().filter(|relay| relay.is_connected())
                    .map(|relay| relay.url().clone()).collect();
                let hint = current_hint(endpoint);
                if let Some(hint) = hint.filter(|hint| watch_shared.policy.check(hint).is_ok()
                    && hint_is_ready(&watch_shared.policy, hint, &connected)) {
                    hint_tx.send_replace(Some(hint.clone()));
                    let _ = watch_shared.events.try_send(AutoEvent::Ready(hint));
                } else { hint_tx.send_replace(None); }
            }
        });
        Ok(Self { shared: Some(shared), expected_inbound: expected, events, hint,
            tasks: vec![accept, addresses], proxies: BTreeMap::new() })
    }

    /// Port must be the application's own native libp2p TCP listener. Remote
    /// signals and invitations must never set this value. Zero disables forwarding.
    pub fn set_local_listener(&self, port: u16) {
        if let Some(shared) = &self.shared { shared.native_port.store(port, Ordering::Release); }
    }

    pub fn hint(&self) -> Option<AutoHint> { self.hint.borrow().clone() }

    /// Receiver-specific domain-separated hashes derived by the engine from
    /// joined room keys. Never pass room keys themselves. Empty means no inbound
    /// admission. This method has no networking or address-publication effects.
    pub fn set_access_tokens(&self, tokens: Vec<[u8; 32]>) -> Result<()> {
        ensure!(tokens.len() <= 32, "Лимит токенов автоматического подключения");
        if let Some(shared) = &self.shared {
            let mut stored = shared.access.write().map_err(|_| anyhow::anyhow!("Токены подключения недоступны"))?;
            stored.fill([0; 32]);
            *stored = tokens;
        }
        Ok(())
    }

    /// Creates/reuses a bounded loopback proxy. Native Swarm dials the returned
    /// Multiaddr with its expected PeerId; Iroh is contacted only after TCP accept.
    pub fn dial(&mut self, hint: &AutoHint, token: [u8; 32]) -> Result<Multiaddr> {
        let shared = self.shared.as_ref().context("Автоподключение выключено")?;
        shared.policy.check(hint)?;
        let peer: PeerId = hint.peer.parse()?;
        ensure!(peer != peer_for_endpoint(shared.endpoint.id())?, "Нельзя подключиться к себе");
        if let Some(proxy) = self.proxies.get_mut(&peer) {
            let mut target = proxy.target.write().map_err(|_| anyhow::anyhow!("Контакт недоступен"))?;
            target.token.fill(0);
            *target = ProxyTarget { hint: hint.clone(), token };
            return Ok(proxy.address.clone());
        }
        ensure!(self.proxies.len() < MAX_CONNECTIONS, "Лимит контактов автоподключения");
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        let listener = TcpListener::from_std(listener)?;
        let target = Arc::new(RwLock::new(ProxyTarget { hint: hint.clone(), token }));
        let address: Multiaddr = format!("/ip4/127.0.0.1/tcp/{port}/p2p/{peer}").parse()?;
        let job_shared = shared.clone();
        let job_target = target.clone();
        let task = tokio::spawn(async move { accept_proxy(listener, job_target, job_shared).await; });
        self.proxies.insert(peer, Proxy { address: address.clone(), target, task });
        Ok(address)
    }

    /// Close this peer's outgoing listener and its active outgoing carriers.
    /// Inbound carriers remain until the native connection or transport closes.
    pub fn remove_proxy(&mut self, peer: &PeerId) {
        if let Some(proxy) = self.proxies.remove(peer) { proxy.task.abort(); }
    }

    pub async fn shutdown(&mut self) {
        self.abort_tasks();
        if let Some(shared) = self.shared.take() {
            let _ = timeout(Duration::from_secs(4), shared.endpoint.close()).await;
        }
        for task in self.tasks.drain(..) { let _ = task.await; }
        self.clear_expected();
    }

    fn abort_tasks(&mut self) {
        for proxy in self.proxies.values() { proxy.task.abort(); }
        self.proxies.clear();
        for task in &self.tasks { task.abort(); }
    }

    fn clear_expected(&self) {
        match self.expected_inbound.write() {
            Ok(mut map) => map.clear(),
            Err(poisoned) => poisoned.into_inner().clear(),
        }
    }
}

impl Drop for AutoTransport {
    fn drop(&mut self) {
        self.abort_tasks();
        self.clear_expected();
        // Aborted task futures drop their endpoint clones on the next runtime
        // poll; call shutdown().await before dropping the runtime when possible.
    }
}

fn current_hint(mut endpoint: EndpointAddr) -> Option<AutoHint> {
    endpoint.addrs.retain(|address| match address {
        TransportAddr::Ip(ip) => ip.port() != 0 && !ip.ip().is_unspecified() && !ip.ip().is_multicast(),
        TransportAddr::Relay(url) => validate_relay_url(url).is_ok(),
        _ => false,
    });
    endpoint.addrs = endpoint.addrs.into_iter().take(MAX_HINT_ADDRS).collect();
    if endpoint.addrs.is_empty() { return None; }
    let peer = peer_for_endpoint(endpoint.id).ok()?.to_string();
    let hint = AutoHint { peer, endpoint };
    validate_hint(&hint).ok()?;
    Some(hint)
}

fn hint_is_ready(policy: &Policy, hint: &AutoHint, connected: &[iroh::RelayUrl]) -> bool {
    matches!(policy, Policy::Local)
        || hint.endpoint.ip_addrs().any(|address| is_global_direct_ip(address.ip()))
        || hint.endpoint.relay_urls().any(|url| connected.contains(url))
}

// Conservative globally assigned unicast addresses. Private, documentation,
// benchmark, mapped and deprecated site-local IPv6 addresses cannot make a
// Public contact ready merely because a local interface advertises them.
fn is_global_direct_ip(ip: IpAddr) -> bool {
    if !is_public_literal(ip) { return false; }
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !(a == 198 && (b == 18 || b == 19))
                && !(a == 192 && ((b == 0 && c == 0) || (b == 88 && c == 99)))
        }
        IpAddr::V6(ip) => {
            let segments = ip.segments();
            (segments[0] & 0xe000) == 0x2000
                && !(segments[0] == 0x2001 && segments[1] < 0x200)
                && segments[0] != 0x2002
                && !(segments[0] == 0x3fff && (segments[1] & 0xf000) == 0)
        }
    }
}

fn failure(shared: &Shared, peer: Option<PeerId>, message: &str) {
    let _ = shared.events.try_send(AutoEvent::Failure {
        peer: peer.map(|peer| peer.to_string()), message: message.into(),
    });
}

async fn accept_connections(shared: Shared) {
    let mut jobs = JoinSet::new();
    loop {
        while jobs.try_join_next().is_some() {}
        tokio::select! {
            _ = jobs.join_next(), if !jobs.is_empty() => {},
            incoming = shared.endpoint.accept() => {
                let Some(incoming) = incoming else { break; };
                let Ok(permit) = shared.permits.clone().try_acquire_owned() else { incoming.refuse(); continue; };
                let shared = shared.clone();
                jobs.spawn(async move {
                    let _permit = permit;
                    let prepared = timeout(HANDSHAKE_TIMEOUT, async {
                        let connection = incoming.await.context("Iroh handshake")?;
                        let close = CloseConnection(connection.clone());
                        ensure!(connection.alpn() == ALPN, "Неверный ALPN");
                        let peer = peer_for_endpoint(connection.remote_id())?;
                        let (send, mut receive) = connection.accept_bi().await.context("Iroh stream")?;
                        let mut token = [0; 32];
                        receive.read_exact(&mut token).await.context("Нет допуска подключения")?;
                        let admitted = {
                            let allowed = shared.access.read().map_err(|_| anyhow::anyhow!("Допуск подключения недоступен"))?;
                            token_matches(&allowed, &token)
                        };
                        token.fill(0);
                        ensure!(admitted, "Подключение не допущено");
                        let port = shared.native_port.load(Ordering::Acquire);
                        ensure!(port != 0, "Нативный listener ещё не готов");
                        let socket = TcpSocket::new_v4()?;
                        socket.bind((Ipv4Addr::LOCALHOST, 0).into())?;
                        // Register before SYN: Gate can cache this authenticated
                        // endpoint identity at its pending-inbound callback.
                        let guard = SourcePortGuard::register(shared.expected.clone(), socket.local_addr()?.port(), peer)?;
                        let tcp = socket.connect((Ipv4Addr::LOCALHOST, port).into()).await?;
                        tcp.set_nodelay(true)?;
                        Ok::<_, anyhow::Error>((connection, close, peer, tcp, send, receive, guard))
                    }).await;
                    match prepared {
                        Ok(Ok((connection, _close, peer, tcp, send, receive, _guard))) => {
                            if bridge(connection, tcp, send, receive, peer, &shared).await.is_err() {
                                failure(&shared, Some(peer), "Автоматический маршрут закрыт");
                            }
                        }
                        _ => failure(&shared, None, "Входящее автоподключение не установлено"),
                    }
                });
            }
        }
    }
    jobs.abort_all();
    while jobs.join_next().await.is_some() {}
}

async fn accept_proxy(listener: TcpListener, target: Arc<RwLock<ProxyTarget>>, shared: Shared) {
    let mut jobs = JoinSet::new();
    loop {
        while jobs.try_join_next().is_some() {}
        tokio::select! {
            _ = jobs.join_next(), if !jobs.is_empty() => {},
            accepted = listener.accept() => {
                let Ok((tcp, source)) = accepted else { break; };
                if !source.ip().is_loopback() { continue; }
                let Ok(permit) = shared.permits.clone().try_acquire_owned() else { continue; };
                let (hint, token) = match target.read() {
                    Ok(target) => (target.hint.clone(), target.token), Err(_) => continue
                };
                let shared = shared.clone();
                jobs.spawn(async move {
                    let _permit = permit;
                    let Ok(peer) = hint.peer.parse::<PeerId>() else { return; };
                    let prepared = timeout(HANDSHAKE_TIMEOUT, async {
                        shared.policy.check(&hint)?;
                        tcp.set_nodelay(true)?;
                        let connection = shared.endpoint.connect(hint.endpoint.clone(), ALPN).await.context("Iroh connect")?;
                        let close = CloseConnection(connection.clone());
                        ensure!(peer_for_endpoint(connection.remote_id())? == peer && connection.alpn() == ALPN, "Подмена контакта");
                        let (mut send, receive) = connection.open_bi().await.context("Iroh stream")?;
                        send.write_all(&token).await.context("Не удалось передать допуск")?;
                        Ok::<_, anyhow::Error>((connection, close, send, receive))
                    }).await;
                    match prepared {
                        Ok(Ok((connection, _close, send, receive))) => {
                            if bridge(connection, tcp, send, receive, peer, &shared).await.is_err() {
                                failure(&shared, Some(peer), "Автоматический маршрут закрыт");
                            }
                        }
                        _ => failure(&shared, Some(peer), "Автоподключение не установлено за10 секунд"),
                    }
                });
            }
        }
    }
    jobs.abort_all();
    while jobs.join_next().await.is_some() {}
}

fn token_matches(allowed: &[[u8; 32]], offered: &[u8; 32]) -> bool {
    let mut matched = subtle::Choice::from(0);
    for token in allowed { matched |= token.ct_eq(offered); }
    bool::from(matched)
}

impl Drop for ProxyTarget {
    fn drop(&mut self) { self.token.fill(0); }
}

struct CloseConnection(Connection);
impl Drop for CloseConnection {
    fn drop(&mut self) { self.0.close(VarInt::from_u32(0), b"carrier closed"); }
}

struct SourcePortGuard { expected: ExpectedInbound, port: u16, peer: PeerId }
impl SourcePortGuard {
    fn register(expected: ExpectedInbound, port: u16, peer: PeerId) -> Result<Self> {
        {
            let mut map = expected.write().map_err(|_| anyhow::anyhow!("Таблица входящих маршрутов недоступна"))?;
            ensure!(!map.contains_key(&port) && map.len() < MAX_CONNECTIONS, "Входящий TCP маршрут уже занят");
            map.insert(port, peer);
        }
        Ok(Self { expected, port, peer })
    }
}
impl Drop for SourcePortGuard {
    fn drop(&mut self) {
        let mut map = match self.expected.write() { Ok(map) => map, Err(poisoned) => poisoned.into_inner() };
        if map.get(&self.port) == Some(&self.peer) { map.remove(&self.port); }
    }
}

async fn bridge(connection: Connection, tcp: TcpStream, mut send: SendStream,
    mut receive: RecvStream, peer: PeerId, shared: &Shared) -> Result<()> {
    let connection_id = connection.stable_id();
    let mut paths = connection.paths_stream();
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let copying = async {
        let upload = async {
            io::copy(&mut tcp_read, &mut send).await?;
            send.finish().context("Iroh FIN")?;
            Ok::<_, anyhow::Error>(())
        };
        let download = async {
            io::copy(&mut receive, &mut tcp_write).await?;
            tcp_write.shutdown().await?;
            Ok::<_, anyhow::Error>(())
        };
        tokio::try_join!(upload, download)?;
        Ok::<_, anyhow::Error>(())
    };
    tokio::pin!(copying);
    let result = loop {
        tokio::select! {
            result = &mut copying => break result,
            snapshot = paths.next() => {
                let Some(snapshot) = snapshot else { break Ok(()); };
                let route = snapshot.iter().find(|path| path.is_selected()).map(|path| {
                    match path.remote_addr() {
                        TransportAddr::Ip(address) => AutoRoute::Direct { address: address.to_string() },
                        TransportAddr::Relay(url) => AutoRoute::Relayed { relay: url.as_str().chars().take(512).collect() },
                        _ => AutoRoute::Unknown,
                    }
                }).unwrap_or(AutoRoute::Unknown);
                let _ = shared.events.try_send(AutoEvent::RouteUpdate { peer: peer.to_string(), connection: connection_id, route });
            }
        }
    };
    let _ = shared.events.try_send(AutoEvent::RouteUpdate { peer: peer.to_string(), connection: connection_id, route: AutoRoute::Closed });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint() -> AutoHint {
        let secret = SecretKey::from_bytes(&[7; 32]);
        AutoHint { peer: peer_for_endpoint(secret.public()).unwrap().to_string(),
            endpoint: EndpointAddr::new(secret.public()).with_ip_addr("127.0.0.1:12345".parse().unwrap()) }
    }

    #[test]
    fn hint_json_roundtrip_and_identity_are_bound() {
        let mut hint = hint();
        let json = serde_json::to_string(&hint).unwrap();
        assert_eq!(AutoHint::from_json(&json).unwrap(), hint);
        assert!(json.contains("\"Ip\":\"127.0.0.1:12345\""));
        hint.peer = identity::Keypair::generate_ed25519().public().to_peer_id().to_string();
        assert!(validate_hint(&hint).is_err());
    }

    #[test]
    fn existing_seed_derives_the_same_noise_identity() {
        let key = identity::Keypair::generate_ed25519();
        let ed = key.clone().try_into_ed25519().unwrap();
        let secret = ed.secret();
        let seed: &[u8; 32] = secret.as_ref().try_into().unwrap();
        assert_eq!(peer_for_endpoint(SecretKey::from_bytes(seed).public()).unwrap(), key.public().to_peer_id());
    }

    #[test]
    fn local_mode_rejects_external_addresses_and_relay_urls_reject_credentials() {
        let mut hint = hint();
        assert!(Policy::Local.check(&hint).is_ok());
        hint.endpoint.addrs.clear();
        hint.endpoint.addrs.insert(TransportAddr::Ip("203.0.113.9:12345".parse().unwrap()));
        assert!(Policy::Local.check(&hint).is_err());
        for text in ["https://user:password@example.com/", "https://example.com/?token=x",
            "https://example.com/#fragment", "http://example.com/", "https://192.168.1.1/"] {
            assert!(validate_relay_url(&text.parse().unwrap()).is_err());
        }
        let local = "http://127.0.0.1:1234/".parse().unwrap();
        assert!(validate_relay_url(&local).is_ok());
        hint.endpoint.addrs = [TransportAddr::Relay(local)].into_iter().collect();
        assert!(Policy::Public.check(&hint).is_err());
    }

    #[test]
    fn inbound_mapping_is_scoped_to_guard_lifetime() {
        let expected = Arc::new(RwLock::new(HashMap::new()));
        let peer = hint().peer.parse().unwrap();
        let guard = SourcePortGuard::register(expected.clone(), 1234, peer).unwrap();
        assert_eq!(expected.read().unwrap().get(&1234), Some(&peer));
        assert!(SourcePortGuard::register(expected.clone(), 1234, peer).is_err());
        drop(guard);
        assert!(expected.read().unwrap().is_empty());
    }

    #[test]
    fn admission_requires_one_exact_receiver_token() {
        assert!(!token_matches(&[], &[1; 32]));
        assert!(!token_matches(&[[2; 32], [3; 32]], &[1; 32]));
        assert!(token_matches(&[[2; 32], [1; 32]], &[1; 32]));
        let mut changed = [1; 32];
        changed[31] ^= 1;
        assert!(!token_matches(&[[1; 32]], &changed));
    }

    #[test]
    fn public_ready_needs_global_ip_or_a_currently_connected_relay() {
        let mut hint = hint();
        assert!(hint_is_ready(&Policy::Local, &hint, &[]));
        assert!(!hint_is_ready(&Policy::Public, &hint, &[]));
        for address in ["8.8.8.8:12345", "[2001:4860:4860::8888]:12345"] {
            hint.endpoint.addrs = [TransportAddr::Ip(address.parse().unwrap())].into_iter().collect();
            assert!(hint_is_ready(&Policy::Public, &hint, &[]));
        }
        for address in ["192.168.1.1:12345", "100.64.0.1:12345", "198.18.0.1:12345",
            "[fc00::1]:12345", "[fec0::1]:12345", "[fe80::1]:12345",
            "[::ffff:8.8.8.8]:12345", "[2001:db8::1]:12345",
            "[2001:2::1]:12345", "[2002::1]:12345", "[3fff::1]:12345"] {
            hint.endpoint.addrs = [TransportAddr::Ip(address.parse().unwrap())].into_iter().collect();
            assert!(!hint_is_ready(&Policy::Public, &hint, &[]));
        }
        let relay: iroh::RelayUrl = "https://relay.example.com/".parse().unwrap();
        hint.endpoint.addrs = [TransportAddr::Relay(relay.clone())].into_iter().collect();
        assert!(!hint_is_ready(&Policy::Public, &hint, &[]));
        assert!(hint_is_ready(&Policy::Public, &hint, &[relay]));
        // A selected URL alone must not stay ready after its relay disconnects.
        assert!(!hint_is_ready(&Policy::Public, &hint, &[]));
    }
}
