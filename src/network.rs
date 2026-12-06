use anyhow::Result;
use libp2p::{dcutr, relay, gossipsub, identify, identity, mdns, noise, ping, request_response, swarm::{NetworkBehaviour,behaviour::toggle::Toggle}, tcp, yamux, Swarm, SwarmBuilder, StreamProtocol, Multiaddr, PeerId};
use serde::{Deserialize, Serialize};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRequest { pub room: String, pub sealed: Vec<u8> }
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireResponse { pub sealed: Vec<u8> }
#[derive(Debug,Serialize,Deserialize)]
pub struct MediaGossip {pub room:String,pub sealed:String}

#[derive(Clone,Debug,Default)]
pub struct Options {
    pub relays:Vec<String>, pub relay_server:bool, pub no_mdns:bool,
    pub relay_only:bool, pub public_addresses:Vec<String>,
    pub auto_mode:crate::auto_transport::AutoMode,pub auto_override:bool,pub auto_relay_only:bool,
}

#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct TunnelRequest {
    pub room:String,pub session:String,pub target_session:String,pub datagrams:Vec<Vec<u8>>,
}
#[derive(Debug,Clone,Serialize,Deserialize)]
pub struct TunnelResponse {pub accepted:bool}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnectionProfile {
    pub version:u8,#[serde(default)] pub relays:Vec<String>,
    #[serde(default)] pub ice_servers:Vec<crate::calls::IceServer>,
    #[serde(default)] pub relay_only:bool,
    #[serde(default="default_media_route")] pub media_route:String,
}
fn default_media_route()->String {"p2p".into()}

pub fn relay_base(value:&str)->Result<Multiaddr> {
    let address=crate::crypto::validate_address(value)?;
    let mut base=Multiaddr::empty();
    for part in address.iter() {
        if matches!(part,libp2p::multiaddr::Protocol::P2pCircuit) {break;}
        base.push(part);
    }
    Ok(base)
}
pub fn circuit(base:&Multiaddr,peer:PeerId)->Multiaddr {
    base.clone().with(libp2p::multiaddr::Protocol::P2pCircuit).with(libp2p::multiaddr::Protocol::P2p(peer))
}
pub fn owned_address(address:Multiaddr,peer:PeerId)->Multiaddr {
    if matches!(address.iter().last(),Some(libp2p::multiaddr::Protocol::P2p(p)) if p==peer) {address}
    else {address.with(libp2p::multiaddr::Protocol::P2p(peer))}
}

#[derive(Debug, Serialize, Deserialize)]
pub enum RequestBody {
    Sync { after: u64, nonce: [u8; 16] },
    Presence { voice: Option<String>,#[serde(default)] contact:Option<(u64,crate::auto_transport::AutoHint)> },
    Voice { channel: String, session: String, sequence: u64, timestamp_ms: u64, samples: Vec<i16> },
}
#[derive(Debug, Serialize, Deserialize)]
pub enum ResponseBody { Sync { nonce: [u8; 16], cursor: u64, more: bool, events: Vec<String> }, Ack }

#[derive(NetworkBehaviour)]
pub struct Behaviour {
    pub gate:crate::connection_gate::Gate,
    pub gossip: gossipsub::Behaviour,
    pub exchange: request_response::cbor::Behaviour<WireRequest, WireResponse>,
    pub media: request_response::cbor::Behaviour<WireRequest, WireResponse>,
    pub tunnel:request_response::cbor::Behaviour<TunnelRequest,TunnelResponse>,
    pub mdns: Toggle<mdns::tokio::Behaviour>,
    pub identify: identify::Behaviour,
    pub ping: ping::Behaviour,
    pub limits: libp2p::connection_limits::Behaviour,
    pub relay_client:relay::client::Behaviour,
    pub relay_server:Toggle<relay::Behaviour>,
    pub dcutr:Toggle<dcutr::Behaviour>,
}

pub fn build(key: &identity::Keypair, port: u16,options:&Options) -> Result<Swarm<Behaviour>> {
    let gossip = gossipsub::Behaviour::new(gossipsub::MessageAuthenticity::Signed(key.clone()),
        gossipsub::ConfigBuilder::default().validation_mode(gossipsub::ValidationMode::Strict)
            .heartbeat_interval(Duration::from_secs(1)).max_transmit_size(500_000).build()
            .map_err(|e| anyhow::anyhow!("{e}"))?).map_err(|e| anyhow::anyhow!("{e}"))?;
    let codec = request_response::cbor::codec::Codec::<WireRequest, WireResponse>::default()
        .set_request_size_maximum(16_384).set_response_size_maximum(5_500_000);
    let local_peer=key.public().to_peer_id();
    let mdns=if options.no_mdns {None} else {Some(mdns::tokio::Behaviour::new(mdns::Config::default(),local_peer)?)};
    let relay_config=relay::Config {max_reservations:32,max_reservations_per_peer:2,max_circuits:32,max_circuits_per_peer:8,
        max_circuit_duration:Duration::from_secs(3600),max_circuit_bytes:1024*1024*1024,..Default::default()};
    let relay_server=options.relay_server.then(||relay::Behaviour::new(local_peer,relay_config));
    let mut swarm = SwarmBuilder::with_existing_identity(key.clone()).with_tokio()
        .with_tcp(tcp::Config::default().nodelay(true), noise::Config::new, yamux::Config::default)?
        .with_quic().with_dns()?
        .with_relay_client(noise::Config::new,yamux::Config::default)?
        .with_behaviour(|_,relay_client| Behaviour {
        gate:crate::connection_gate::Gate {circuit_only:options.relay_only,relay_peers:options.relays.iter().filter_map(|r|relay_base(r).ok()).filter_map(|a|match a.iter().last() {Some(libp2p::multiaddr::Protocol::P2p(p))=>Some(p),_=>None}).collect(),auto_inbound:Default::default(),pending_auto:Default::default()},
        gossip,
        exchange: request_response::Behaviour::with_codec(codec,
            [(StreamProtocol::new("/volna/exchange/1"), request_response::ProtocolSupport::Full)],
            request_response::Config::default().with_request_timeout(Duration::from_secs(5)).with_max_concurrent_streams(64)),
        media:request_response::Behaviour::with_codec(request_response::cbor::codec::Codec::<WireRequest,WireResponse>::default()
            .set_request_size_maximum(512*1024).set_response_size_maximum(1024),
            [(StreamProtocol::new("/volna/media/1"),request_response::ProtocolSupport::Full)],
            request_response::Config::default().with_request_timeout(Duration::from_secs(5)).with_max_concurrent_streams(32)),
        tunnel:request_response::Behaviour::with_codec(request_response::cbor::codec::Codec::<TunnelRequest,TunnelResponse>::default()
            .set_request_size_maximum(160*1024).set_response_size_maximum(1024),
            [(StreamProtocol::new("/volna/rtc-tunnel/1"),request_response::ProtocolSupport::Full)],
            request_response::Config::default().with_request_timeout(Duration::from_secs(2)).with_max_concurrent_streams(64)),
        mdns:mdns.into(),
        identify: identify::Behaviour::new(identify::Config::new("/volna/1".into(), key.public()).with_agent_version("volna/0.3".into())),
        ping: ping::Behaviour::new(ping::Config::new().with_interval(Duration::from_secs(15))),
        limits: libp2p::connection_limits::Behaviour::new(libp2p::connection_limits::ConnectionLimits::default()
            .with_max_pending_incoming(Some(16)).with_max_pending_outgoing(Some(16))
            .with_max_established_incoming(Some(32)).with_max_established_outgoing(Some(32)).with_max_established_per_peer(Some(4))),
        relay_client,relay_server:relay_server.into(),dcutr:(!options.relay_only).then(||dcutr::Behaviour::new(local_peer)).into(),
    })?.with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(300))).build();
    swarm.listen_on(format!("/ip4/0.0.0.0/tcp/{port}").parse()?)?;
    swarm.listen_on(format!("/ip4/0.0.0.0/udp/{port}/quic-v1").parse()?)?;
    let _=swarm.listen_on(format!("/ip6/::/tcp/{port}").parse()?);
    let _=swarm.listen_on(format!("/ip6/::/udp/{port}/quic-v1").parse()?);
    for value in &options.public_addresses {
        let address=if value.contains("/p2p/") {crate::crypto::validate_address(value)?} else {crate::crypto::validate_address(&format!("{value}/p2p/{local_peer}"))?};
        anyhow::ensure!(!address.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::P2pCircuit)),"Публичный адрес должен быть прямым");
        let mut transport=address;transport.pop();swarm.add_external_address(transport);
    }
    Ok(swarm)
}

pub fn topic(room: &str) -> gossipsub::IdentTopic { gossipsub::IdentTopic::new(format!("volna/v1/{room}")) }
pub fn media_topic(room:&str)->gossipsub::IdentTopic {gossipsub::IdentTopic::new(format!("volna/media/v1/{room}"))}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peer_addresses_allow_one_authenticated_relay_and_quic_only() {
        let relay=identity::Keypair::generate_ed25519().public().to_peer_id();
        let peer=identity::Keypair::generate_ed25519().public().to_peer_id();
        let base=format!("/dns4/peer.example/tcp/41234/p2p/{relay}");
        let routed=format!("{base}/p2p-circuit/p2p/{peer}");
        assert_eq!(relay_base(&routed).unwrap().to_string(),base);
        assert!(crate::crypto::validate_address(&routed).is_ok());
        assert!(crate::crypto::validate_address(&format!("{routed}/p2p-circuit/p2p/{relay}")).is_err());
        assert!(crate::crypto::validate_address(&format!("/ip4/127.0.0.1/udp/9123/quic-v1/p2p/{peer}")).is_ok());
        for value in [format!("/ip4/0.0.0.0/tcp/9/p2p/{peer}"),format!("/ip4/127.0.0.1/udp/9/p2p/{peer}"),format!("/dns4/bad_name/tcp/9/p2p/{peer}")] {assert!(crate::crypto::validate_address(&value).is_err());}
        let owned=owned_address(routed.parse().unwrap(),peer);
        assert_eq!(owned.to_string(),routed);
    }
}
