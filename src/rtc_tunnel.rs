//! Browser UDP <-> authenticated native P2P transport adapter.
//!
//! This module never dials an address received from a remote peer. It binds one
//! nonblocking 127.0.0.1 socket per peer/session. A browser destination is learned
//! only from an actual local datagram, a previously authenticated browser ICE
//! candidate's port, and the engine's local-interface whitelist.
//!
//! The engine must authenticate room/peer/both sessions before forward_incoming,
//! call drain_outgoing about every 10 ms, and clear/drop peers on session loss.
//! This is an opaque datagram carrier: DTLS/SRTP remain browser end-to-end.

use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    io::ErrorKind,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use libp2p::PeerId;

pub const MAX_PEERS: usize = 8;
pub const MAX_DATAGRAM_BYTES: usize = 65_507;
pub const MAX_BATCH_BYTES: usize = 48 * 1024;
pub const MAX_BATCH_DATAGRAMS: usize = 32;
const MAX_QUEUE_BYTES: usize = 256 * 1024;
const MAX_QUEUE_DATAGRAMS: usize = 256;
const MAX_PACKET_AGE: Duration = Duration::from_millis(250);
const MAX_LOCAL_IPS: usize = 64;
const MAX_CANDIDATE_PORTS: usize = 64;
const MAX_OBSERVED_ENDPOINTS: usize = 8;
// ICE consent/RTCP refresh active sockets. Remote traffic alone must never keep
// an obsolete local UDP destination alive after restart or port reuse.
const MAX_ENDPOINT_IDLE: Duration = Duration::from_secs(30);
const MAX_RECEIVES_PER_PEER: usize = 32;
const MAX_CANDIDATE_BYTES: usize = 4096;
const MAX_SDP_BYTES: usize = 128 * 1024;

#[derive(Clone)]
pub struct OutboundDatagram {
    pub peer: PeerId,
    pub room: String,
    pub local_session: String,
    pub remote_session: String,
    pub bytes: Vec<u8>,
}

// Do not accidentally log RTP, STUN credentials, or DTLS handshake bytes.
impl fmt::Debug for OutboundDatagram {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutboundDatagram")
            .field("peer", &self.peer)
            .field("length", &self.bytes.len())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug, Default)]
pub struct TunnelStats {
    pub captured: u64,
    pub forwarded: u64,
    pub invalid_source_drops: u64,
    pub oversized_drops: u64,
    pub queue_drops: u64,
    pub stale_drops: u64,
    pub udp_send_drops: u64,
    pub no_destination_drops: u64,
}

#[derive(Clone, PartialEq, Eq)]
struct Route {
    room: String,
    local_session: String,
    remote_session: String,
}

impl Route {
    fn new(room: &str, local_session: &str, remote_session: &str) -> Result<Self> {
        ensure!(room.len() == 64 && room.bytes().all(|b| b.is_ascii_hexdigit()), "Неверное сообщество UDP туннеля");
        for session in [local_session, remote_session] {
            ensure!(session.len() == 36 && uuid::Uuid::parse_str(session).is_ok(), "Неверная сессия UDP туннеля");
        }
        Ok(Self { room: room.into(), local_session: local_session.into(), remote_session: remote_session.into() })
    }

    fn matches(&self, room: &str, local_session: &str, remote_session: &str) -> bool {
        self.room == room && self.local_session == local_session && self.remote_session == remote_session
    }
}

struct QueuedDatagram {
    received: Instant,
    bytes: Vec<u8>,
}

struct Proxy {
    route: Route,
    socket: UdpSocket,
    address: SocketAddr,
    candidate_ports: BTreeSet<u16>,
    observed: BTreeMap<SocketAddr, Instant>,
    outgoing: VecDeque<QueuedDatagram>,
    queued_bytes: usize,
}

impl Proxy {
    fn new(route: Route) -> Result<Self> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).context("Не удалось открыть локальный UDP прокси")?;
        socket.set_nonblocking(true)?;
        let address = socket.local_addr()?;
        ensure!(address.ip() == IpAddr::V4(Ipv4Addr::LOCALHOST), "UDP прокси должен быть loopback");
        Ok(Self { route, socket, address, candidate_ports: BTreeSet::new(), observed: BTreeMap::new(), outgoing: VecDeque::new(), queued_bytes: 0 })
    }

    fn expire(&mut self, now: Instant, stats: &mut TunnelStats) {
        self.observed.retain(|_, seen| now.saturating_duration_since(*seen) <= MAX_ENDPOINT_IDLE);
        while self.outgoing.front().is_some_and(|p| now.saturating_duration_since(p.received) > MAX_PACKET_AGE) {
            if let Some(old) = self.outgoing.pop_front() {
                self.queued_bytes = self.queued_bytes.saturating_sub(old.bytes.len());
                stats.stale_drops = stats.stale_drops.saturating_add(1);
            }
        }
    }

    fn capture(&mut self, whitelist: &BTreeSet<IpAddr>, now: Instant, stats: &mut TunnelStats) {
        self.expire(now, stats);
        let mut bytes = [0_u8; MAX_DATAGRAM_BYTES + 1];
        for _ in 0..MAX_RECEIVES_PER_PEER {
            let (length, source) = match self.socket.recv_from(&mut bytes) {
                Ok(value) => value,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            };
            if !whitelist.contains(&source.ip()) || !self.candidate_ports.contains(&source.port()) {
                stats.invalid_source_drops = stats.invalid_source_drops.saturating_add(1);
                continue;
            }
            if length == 0 { continue; }
            if length > MAX_DATAGRAM_BYTES || length > MAX_BATCH_BYTES {
                // Native wire batches are limited to 48 KiB. No implicit UDP
                // fragmentation/reassembly is claimed by this adapter.
                stats.oversized_drops = stats.oversized_drops.saturating_add(1);
                continue;
            }
            if !self.observed.contains_key(&source) && self.observed.len() >= MAX_OBSERVED_ENDPOINTS {
                if let Some(oldest) = self.observed.iter().min_by_key(|(_, seen)| **seen).map(|(address, _)| *address) {
                    self.observed.remove(&oldest);
                }
            }
            self.observed.insert(source, now);
            while self.queued_bytes + length > MAX_QUEUE_BYTES || self.outgoing.len() >= MAX_QUEUE_DATAGRAMS {
                let Some(old) = self.outgoing.pop_front() else { break };
                self.queued_bytes = self.queued_bytes.saturating_sub(old.bytes.len());
                stats.queue_drops = stats.queue_drops.saturating_add(1);
            }
            self.outgoing.push_back(QueuedDatagram { received: now, bytes: bytes[..length].to_vec() });
            self.queued_bytes += length;
            stats.captured = stats.captured.saturating_add(1);
        }
    }
}

pub struct RtcTunnel {
    whitelist: BTreeSet<IpAddr>,
    peers: BTreeMap<PeerId, Proxy>,
    drain_round: usize,
    stats: TunnelStats,
}

impl RtcTunnel {
    pub fn new(local_ips: impl IntoIterator<Item = IpAddr>) -> Result<Self> {
        let mut tunnel = Self { whitelist: BTreeSet::new(), peers: BTreeMap::new(), drain_round: 0, stats: TunnelStats::default() };
        tunnel.set_local_ips(local_ips)?;
        Ok(tunnel)
    }

    /// Only actual local listener/interface IPs supplied by the engine belong here.
    pub fn set_local_ips(&mut self, local_ips: impl IntoIterator<Item = IpAddr>) -> Result<()> {
        let mut whitelist = BTreeSet::from([IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        for ip in local_ips {
            ensure!(!ip.is_unspecified() && !ip.is_multicast(), "Неверный локальный IP UDP туннеля");
            ensure!(whitelist.contains(&ip) || whitelist.len() < MAX_LOCAL_IPS, "Слишком много локальных IP");
            whitelist.insert(ip);
        }
        for proxy in self.peers.values_mut() { proxy.observed.retain(|address, _| whitelist.contains(&address.ip())); }
        self.whitelist = whitelist;
        Ok(())
    }

    pub fn configure(&mut self, peer: PeerId, room: &str, local_session: &str, remote_session: &str) -> Result<SocketAddr> {
        let route = Route::new(room, local_session, remote_session)?;
        if let Some(proxy) = self.peers.get(&peer).filter(|p| p.route == route) { return Ok(proxy.address); }
        ensure!(self.peers.contains_key(&peer) || self.peers.len() < MAX_PEERS, "Лимит UDP медиапиров");
        let proxy = Proxy::new(route)?;
        let address = proxy.address;
        // Replacing a route drops its socket, learned endpoints and queued bytes.
        self.peers.insert(peer, proxy);
        Ok(address)
    }

    fn proxy(&self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str) -> Result<&Proxy> {
        self.peers.get(peer).filter(|p| p.route.matches(room, local_session, remote_session)).context("UDP маршрут этой сессии уже закрыт")
    }

    fn proxy_mut(&mut self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str) -> Result<&mut Proxy> {
        self.peers.get_mut(peer).filter(|p| p.route.matches(room, local_session, remote_session)).context("UDP маршрут этой сессии уже закрыт")
    }

    /// Call ONLY on authenticated local browser input, never a remote signal.
    /// mDNS hostnames are not resolved: only their authenticated candidate port
    /// is retained until an actual whitelisted local UDP source is observed.
    pub fn remember_local_candidate(&mut self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str, candidate: &str) -> Result<bool> {
        let Some(candidate) = Candidate::parse(candidate)? else { return Ok(false) };
        if !candidate.is_local_host(&self.whitelist) { return Ok(false); }
        let proxy = self.proxy_mut(peer, room, local_session, remote_session)?;
        ensure!(proxy.candidate_ports.contains(&candidate.port) || proxy.candidate_ports.len() < MAX_CANDIDATE_PORTS, "Слишком много портов ICE; подключитесь заново");
        proxy.candidate_ports.insert(candidate.port);
        Ok(true)
    }

    pub fn remember_local_sdp(&mut self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str, sdp: &str) -> Result<usize> {
        validate_sdp_size(sdp)?;
        let mut ports = BTreeSet::new();
        for line in sdp.lines() {
            if let Some(line) = line.strip_prefix("a=candidate:") {
                if let Some(candidate) = Candidate::parse(&format!("candidate:{line}"))? {
                    if candidate.is_local_host(&self.whitelist) { ports.insert(candidate.port); }
                }
            }
        }
        let proxy = self.proxy_mut(peer, room, local_session, remote_session)?;
        ensure!(proxy.candidate_ports.union(&ports).count() <= MAX_CANDIDATE_PORTS, "Слишком много портов ICE; подключитесь заново");
        let count = ports.len();
        proxy.candidate_ports.extend(ports);
        Ok(count)
    }

    pub fn rewrite_remote_candidate(&self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str, candidate: &str) -> Result<Option<String>> {
        let proxy = self.proxy(peer, room, local_session, remote_session)?;
        Ok(Candidate::parse(candidate)?.map(|c| c.rewrite(proxy.address.port())))
    }

    pub fn rewrite_remote_sdp(&self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str, sdp: &str) -> Result<String> {
        validate_sdp_size(sdp)?;
        let port = self.proxy(peer, room, local_session, remote_session)?.address.port();
        let mut output = Vec::new();
        for raw in sdp.lines() {
            let line = raw.trim_end_matches('\r');
            if line.starts_with("a=candidate:") {
                if let Some(candidate) = Candidate::parse(line)? { output.push(format!("a={}", candidate.rewrite(port))); }
            } else if line.starts_with("a=remote-candidates:") {
                // Do not preserve a previously selected direct network path.
            } else if line.starts_with("c=") {
                output.push("c=IN IP4 127.0.0.1".into());
            } else if let Some(media) = line.strip_prefix("m=") {
                let mut fields: Vec<_> = media.split_ascii_whitespace().map(str::to_owned).collect();
                ensure!(fields.len() >= 3, "Неверная медиастрока SDP");
                if fields[1] != "0" { fields[1] = port.to_string(); }
                output.push(format!("m={}", fields.join(" ")));
            } else if line.starts_with("a=rtcp:") {
                output.push(format!("a=rtcp:{port} IN IP4 127.0.0.1"));
            } else {
                output.push(line.into());
            }
        }
        Ok(output.join("\r\n") + "\r\n")
    }

    /// Poll all sockets and return one bounded, fairly scheduled native batch.
    /// The caller groups by peer/session and preserves datagram boundaries.
    pub fn drain_outgoing(&mut self) -> Vec<OutboundDatagram> {
        let now = Instant::now();
        for proxy in self.peers.values_mut() { proxy.capture(&self.whitelist, now, &mut self.stats); }
        let keys: Vec<_> = self.peers.keys().copied().collect();
        let mut output = Vec::new();
        let mut bytes = 0;
        if keys.is_empty() { return output; }
        for step in 0..MAX_BATCH_DATAGRAMS * keys.len() {
            if output.len() >= MAX_BATCH_DATAGRAMS { break; }
            let peer = keys[self.drain_round.wrapping_add(step) % keys.len()];
            let Some(proxy) = self.peers.get_mut(&peer) else { continue };
            proxy.expire(now, &mut self.stats);
            let Some(front) = proxy.outgoing.front() else { continue };
            if bytes + front.bytes.len() > MAX_BATCH_BYTES { continue; }
            let Some(packet) = proxy.outgoing.pop_front() else { continue };
            proxy.queued_bytes = proxy.queued_bytes.saturating_sub(packet.bytes.len());
            bytes += packet.bytes.len();
            output.push(OutboundDatagram { peer, room: proxy.route.room.clone(), local_session: proxy.route.local_session.clone(), remote_session: proxy.route.remote_session.clone(), bytes: packet.bytes });
        }
        self.drain_round = self.drain_round.wrapping_add(1);
        output
    }

    /// Engine must authenticate the origin and match room/both sessions first.
    /// Fan-out handles multiple ICE base sockets without trusting remote IPs.
    /// Returns the number of local endpoints receiving this datagram. WouldBlock
    /// is a counted UDP drop, never an unbounded retry or blocking send.
    pub fn forward_incoming(&mut self, peer: &PeerId, room: &str, local_session: &str, remote_session: &str, bytes: &[u8]) -> Result<usize> {
        ensure!(!bytes.is_empty() && bytes.len() <= MAX_DATAGRAM_BYTES, "Неверный размер UDP пакета");
        self.proxy(peer, room, local_session, remote_session)?;
        if let Some(proxy) = self.peers.get_mut(peer) {
            proxy.expire(Instant::now(), &mut self.stats);
        }
        let proxy = self.peers.get(peer).context("UDP маршрут закрыт")?;
        let destinations: Vec<_> = proxy.observed.keys().copied()
            .filter(|address| self.whitelist.contains(&address.ip()) && proxy.candidate_ports.contains(&address.port())).collect();
        if destinations.is_empty() { self.stats.no_destination_drops = self.stats.no_destination_drops.saturating_add(1); }
        let mut delivered = 0;
        for destination in destinations {
            match proxy.socket.send_to(bytes, destination) {
                Ok(length) if length == bytes.len() => { delivered += 1; self.stats.forwarded = self.stats.forwarded.saturating_add(1); }
                _ => { self.stats.udp_send_drops = self.stats.udp_send_drops.saturating_add(1); }
            }
        }
        Ok(delivered)
    }

    pub fn drop_peer(&mut self, peer: &PeerId) { self.peers.remove(peer); }
    pub fn clear(&mut self) { self.peers.clear(); }
    pub fn stats(&self) -> TunnelStats { self.stats.clone() }
}

struct Candidate {
    fields: Vec<String>,
    port: u16,
}

impl Candidate {
    fn parse(value: &str) -> Result<Option<Self>> {
        if value.is_empty() { return Ok(None); }
        ensure!(value.len() <= MAX_CANDIDATE_BYTES && !value.chars().any(|c| c.is_control() && c != '\t'), "Неверная строка ICE");
        let value = value.strip_prefix("a=").unwrap_or(value);
        let Some(body) = value.strip_prefix("candidate:") else { bail!("Нет префикса ICE candidate"); };
        let fields: Vec<_> = body.split_ascii_whitespace().map(str::to_owned).collect();
        ensure!(fields.len() >= 8 && !fields[0].is_empty(), "Неверные поля ICE");
        let component: u16 = fields[1].parse().context("Неверный компонент ICE")?;
        if !fields[2].eq_ignore_ascii_case("udp") { return Ok(None); }
        ensure!((1..=2).contains(&component), "Неверный компонент ICE");
        let _: u32 = fields[3].parse().context("Неверный приоритет ICE")?;
        let port: u16 = fields[5].parse().context("Неверный порт ICE")?;
        ensure!(port != 0 && fields[6].eq_ignore_ascii_case("typ") && ["host", "srflx", "prflx", "relay"].contains(&fields[7].as_str()), "Неверный тип или порт ICE");
        Ok(Some(Self { fields, port }))
    }

    fn is_local_host(&self, whitelist: &BTreeSet<IpAddr>) -> bool {
        if self.fields[7] != "host" { return false; }
        let address = &self.fields[4];
        if let Ok(ip) = address.parse::<IpAddr>() { return whitelist.contains(&ip); }
        let hostname = address.trim_end_matches('.');
        hostname.len() <= 253 && hostname.to_ascii_lowercase().ends_with(".local")
            && hostname.split('.').all(|label| !label.is_empty() && label.len() <= 63 && label.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
    }

    fn rewrite(mut self, port: u16) -> String {
        self.fields[2] = "udp".into();
        self.fields[4] = "127.0.0.1".into();
        self.fields[5] = port.to_string();
        // Related addresses are diagnostic/base-address metadata; rewrite them
        // too so no default path points at the original remote network.
        let mut index = 8;
        while index + 1 < self.fields.len() {
            match self.fields[index].as_str() {
                "raddr" => self.fields[index + 1] = "127.0.0.1".into(),
                "rport" => self.fields[index + 1] = port.to_string(),
                _ => {},
            }
            index += 2;
        }
        format!("candidate:{}", self.fields.join(" "))
    }
}

fn validate_sdp_size(sdp: &str) -> Result<()> {
    ensure!(sdp.len() <= MAX_SDP_BYTES && !sdp.contains('\0'), "Неверный размер SDP");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidate_rewrite_uses_only_proxy_and_preserves_ice_generation() {
        let candidate = Candidate::parse("candidate:7 1 UDP 2122260223 203.0.113.8 52000 typ srflx raddr 10.1.2.3 rport 50000 generation 0 ufrag abc").unwrap().unwrap();
        let rewritten = candidate.rewrite(31000);
        assert!(rewritten.contains("127.0.0.1 31000 typ srflx"));
        assert!(rewritten.contains("raddr 127.0.0.1 rport 31000"));
        assert!(rewritten.ends_with("ufrag abc"));
        assert!(!rewritten.contains("203.0.113.8"));
    }

    #[test]
    fn local_candidates_do_not_register_remote_or_arbitrary_dns_destinations() {
        let whitelist = BTreeSet::from([IpAddr::V4(Ipv4Addr::LOCALHOST)]);
        let candidate = |address: &str| Candidate::parse(&format!("candidate:7 1 udp 100 {address} 52000 typ host")).unwrap().unwrap();
        assert!(candidate("127.0.0.1").is_local_host(&whitelist));
        assert!(candidate("cc000000-0000.local").is_local_host(&whitelist));
        assert!(!candidate("203.0.113.8").is_local_host(&whitelist));
        assert!(!candidate("example.com").is_local_host(&whitelist));
        assert!(Candidate::parse("candidate:7 1 tcp 100 127.0.0.1 52000 typ host tcptype passive").unwrap().is_none());
        assert!(Candidate::parse("candidate:7 1 udp 100 127.0.0.1 52000 typ host\r\na=candidate:evil").is_err());
    }

    #[test]
    fn route_context_requires_both_sessions_and_room() {
        let a = uuid::Uuid::new_v4().to_string();
        let b = uuid::Uuid::new_v4().to_string();
        let room = "a".repeat(64);
        let route = Route::new(&room, &a, &b).unwrap();
        assert!(route.matches(&room, &a, &b));
        assert!(!route.matches(&room, &b, &a));
        assert!(!route.matches(&"b".repeat(64), &a, &b));
        assert!(Route::new(&room, "old-session", &b).is_err());
    }
    #[test]
    fn real_udp_bridge_only_learns_authorized_browser_endpoints_and_drops_old_sessions() {
        let peer=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let local=uuid::Uuid::new_v4().to_string();let remote=uuid::Uuid::new_v4().to_string();let room="a".repeat(64);
        let mut tunnel=RtcTunnel::new([]).unwrap();let proxy=tunnel.configure(peer,&room,&local,&remote).unwrap();
        let browser=UdpSocket::bind((Ipv4Addr::LOCALHOST,0)).unwrap();browser.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let other=UdpSocket::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let port=browser.local_addr().unwrap().port();
        tunnel.remember_local_candidate(&peer,&room,&local,&remote,&format!("candidate:7 1 udp 100 127.0.0.1 {port} typ host")).unwrap();
        other.send_to(b"unauthorized source",proxy).unwrap();
        assert!(tunnel.drain_outgoing().is_empty());
        assert_eq!(tunnel.forward_incoming(&peer,&room,&local,&remote,b"no observed endpoint").unwrap(),0);
        browser.send_to(b"opaque outgoing",proxy).unwrap();
        let sent=tunnel.drain_outgoing();assert_eq!(sent.len(),1);assert_eq!(sent[0].bytes,b"opaque outgoing");
        assert_eq!(tunnel.forward_incoming(&peer,&room,&local,&remote,b"opaque incoming").unwrap(),1);
        let mut bytes=[0u8;100];let (size,from)=browser.recv_from(&mut bytes).unwrap();assert_eq!(&bytes[..size],b"opaque incoming");assert_eq!(from,proxy);
        tunnel.drop_peer(&peer);assert!(tunnel.forward_incoming(&peer,&room,&local,&remote,b"stale").is_err());
    }

    #[test]
    fn stale_browser_destination_expires_and_requires_a_new_local_datagram() {
        let peer=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let local=uuid::Uuid::new_v4().to_string();let remote=uuid::Uuid::new_v4().to_string();let room="b".repeat(64);
        let mut tunnel=RtcTunnel::new([]).unwrap();let address=tunnel.configure(peer,&room,&local,&remote).unwrap();
        let browser=UdpSocket::bind((Ipv4Addr::LOCALHOST,0)).unwrap();
        let endpoint=browser.local_addr().unwrap();
        tunnel.remember_local_candidate(&peer,&room,&local,&remote,&format!("candidate:7 1 udp 100 127.0.0.1 {} typ host",endpoint.port())).unwrap();
        browser.send_to(b"initial consent",address).unwrap();
        assert_eq!(tunnel.drain_outgoing().len(),1);
        tunnel.peers.get_mut(&peer).unwrap().observed.insert(endpoint,Instant::now()-MAX_ENDPOINT_IDLE-Duration::from_secs(1));
        assert_eq!(tunnel.forward_incoming(&peer,&room,&local,&remote,b"remote cannot renew consent").unwrap(),0);
        assert!(tunnel.peers.get(&peer).unwrap().observed.is_empty());
        assert_eq!(tunnel.forward_incoming(&peer,&room,&local,&remote,b"still not a destination").unwrap(),0);
        browser.send_to(b"renewed local consent",address).unwrap();
        assert_eq!(tunnel.drain_outgoing().len(),1);
        assert_eq!(tunnel.forward_incoming(&peer,&room,&local,&remote,b"allowed again").unwrap(),1);
    }
}
