//! Enforce circuit-only diagnostics before any application streams can open.
use std::{collections::{BTreeSet,HashMap},convert::Infallible,task::{Context,Poll}};
use libp2p::{Multiaddr,PeerId,core::{Endpoint,transport::PortUse},swarm::{NetworkBehaviour,ConnectionId,ConnectionDenied,THandler,THandlerInEvent,THandlerOutEvent,FromSwarm,ToSwarm,dummy}};

pub struct Gate {pub circuit_only:bool,pub relay_peers:BTreeSet<PeerId>,pub auto_inbound:crate::auto_transport::ExpectedInbound,pub pending_auto:HashMap<ConnectionId,PeerId>}
impl Gate {
    fn check(&self,peer:PeerId,addresses:&[&Multiaddr])->Result<dummy::ConnectionHandler,ConnectionDenied> {
        let relayed=addresses.iter().any(|a|a.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::P2pCircuit)));
        if self.circuit_only && !relayed && !self.relay_peers.contains(&peer) {
            return Err(ConnectionDenied::new(std::io::Error::other("Circuit-only policy rejects direct participant connections")));
        }
        Ok(dummy::ConnectionHandler)
    }
}
impl NetworkBehaviour for Gate {
    type ConnectionHandler=dummy::ConnectionHandler;
    type ToSwarm=Infallible;
    fn handle_pending_inbound_connection(&mut self,id:ConnectionId,_:&Multiaddr,remote:&Multiaddr)->Result<(),ConnectionDenied> {
        if remote.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::Ip4(ip) if ip.is_loopback())) {
            if let Some(port)=remote.iter().find_map(|p|match p {libp2p::multiaddr::Protocol::Tcp(port)=>Some(port),_=>None}) {
                let expected=self.auto_inbound.read().map_err(|_|ConnectionDenied::new(std::io::Error::other("Automatic identity gate unavailable")))?;
                if let Some(peer)=expected.get(&port) {
                    if self.pending_auto.len()>=64 {return Err(ConnectionDenied::new(std::io::Error::other("Pending automatic connections limit")));}
                    self.pending_auto.insert(id,*peer);
                }
            }
        }
        Ok(())
    }
    fn handle_established_inbound_connection(&mut self,id:ConnectionId,peer:PeerId,local:&Multiaddr,remote:&Multiaddr)->Result<THandler<Self>,ConnectionDenied> {
        if self.pending_auto.remove(&id).is_some_and(|expected|expected!=peer) {return Err(ConnectionDenied::new(std::io::Error::other("Automatic endpoint and Noise identity differ")));}
        if remote.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::Ip4(ip) if ip.is_loopback())) {
            if let Some(port)=remote.iter().find_map(|p|match p {libp2p::multiaddr::Protocol::Tcp(port)=>Some(port),_=>None}) {
                let expected=self.auto_inbound.read().map_err(|_|ConnectionDenied::new(std::io::Error::other("Automatic identity gate unavailable")))?;
                if expected.get(&port).is_some_and(|p|*p!=peer) {return Err(ConnectionDenied::new(std::io::Error::other("Automatic endpoint and Noise identity differ")));}
            }
        }
        self.check(peer,&[local,remote])
    }
    fn handle_established_outbound_connection(&mut self,_:ConnectionId,peer:PeerId,address:&Multiaddr,_:Endpoint,_:PortUse)->Result<THandler<Self>,ConnectionDenied> {self.check(peer,&[address])}
    fn on_swarm_event(&mut self,event:FromSwarm) {
        match event {
            FromSwarm::ConnectionEstablished(event)=>{self.pending_auto.remove(&event.connection_id);},
            FromSwarm::ConnectionClosed(event)=>{self.pending_auto.remove(&event.connection_id);},
            FromSwarm::ListenFailure(event)=>{self.pending_auto.remove(&event.connection_id);},
            _=>{},
        }
    }
    fn on_connection_handler_event(&mut self,_:PeerId,_:ConnectionId,event:THandlerOutEvent<Self>) {match event {}}
    fn poll(&mut self,_:&mut Context<'_>)->Poll<ToSwarm<Self::ToSwarm,THandlerInEvent<Self>>> {Poll::Pending}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn direct_incoming_and_outgoing_clients_are_denied_but_relay_is_allowed() {
        let relay=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let other=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let gate=Gate {circuit_only:true,relay_peers:BTreeSet::from([relay]),auto_inbound:Default::default(),pending_auto:Default::default()};
        let direct="/ip4/127.0.0.1/tcp/9000".parse().unwrap();
        let circuit=format!("/ip4/127.0.0.1/tcp/9000/p2p/{relay}/p2p-circuit").parse().unwrap();
        assert!(gate.check(other,&[&direct]).is_err());
        assert!(gate.check(relay,&[&direct]).is_ok());
        assert!(gate.check(other,&[&circuit,&direct]).is_ok());
    }
    #[test]
    fn automatic_identity_binding_survives_carrier_close_before_noise_finishes() {
        let expected=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let different=libp2p::identity::Keypair::generate_ed25519().public().to_peer_id();
        let mut gate=Gate {circuit_only:false,relay_peers:Default::default(),auto_inbound:Default::default(),pending_auto:Default::default()};
        let id=ConnectionId::new_unchecked(7);
        let local="/ip4/127.0.0.1/tcp/9000".parse().unwrap();let remote="/ip4/127.0.0.1/tcp/12000".parse().unwrap();
        gate.auto_inbound.write().unwrap().insert(12000,expected);
        gate.handle_pending_inbound_connection(id,&local,&remote).unwrap();
        gate.auto_inbound.write().unwrap().clear();
        assert!(gate.handle_established_inbound_connection(id,different,&local,&remote).is_err());
        assert!(gate.pending_auto.is_empty());
    }
}
