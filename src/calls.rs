//! Ephemeral, bounded call membership and authenticated WebRTC signalling.
//! Audio/video bytes never pass through this module or the chat transport.
use anyhow::{Context, Result, ensure};
use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::{BTreeMap, VecDeque}, time::{Duration, Instant}};

pub const MAX_CALL_PEERS: usize = 8;
pub const MAX_SIGNAL_BYTES: usize = 96 * 1024;

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag="op",rename_all="snake_case",deny_unknown_fields)]
pub enum MediaCommand {
    Join { room:String, channel:String },
    Leave,
    Controls { mic:bool, deafened:bool, camera:bool, screen:bool },
    Signal { to:String, source_session:String, target_session:String, data:Value },
    IceServers { urls:Vec<String> },
    IceConfig {servers:Vec<IceServer>,relay_only:bool},
    MediaRoute {route:String},
    Heartbeat,
}

#[derive(Clone,Default,Serialize,Deserialize)]
#[serde(default,deny_unknown_fields)]
pub struct IceServer {pub urls:Vec<String>,pub username:String,pub credential:String}
impl std::fmt::Debug for IceServer {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.debug_struct("IceServer").field("urls",&self.urls).field("credentials",&"<redacted>").finish()}
}
pub fn validate_ice_config(servers:&[IceServer],relay_only:bool)->Result<()> {
    ensure!(servers.len()<=4,"Допустимо до4 ICE узлов");let mut has_turn=false;
    for server in servers {
        ensure!(!server.urls.is_empty() && server.urls.len()<=4,"Укажите от1 до4 адресов узла");
        ensure!(server.username.len()<=256 && server.credential.len()<=512 && !server.username.chars().chain(server.credential.chars()).any(char::is_control),"Неверные данные доступа ICE");
        for url in &server.urls {
            ensure!(url.len()<=256 && !url.chars().any(|c|c.is_control() || c.is_whitespace()) && !url.contains(['@','/','#']),"Неверный ICE адрес");
            let (scheme,rest)=url.split_once(':').context("Укажите stun:/turn: адрес")?;
            ensure!(["stun","stuns","turn","turns"].contains(&scheme),"Неизвестный ICE протокол");
            let (host,query)=rest.split_once('?').map_or((rest,None),|(a,b)|(a,Some(b)));
            ensure!(query.is_none_or(|q|q=="transport=udp" || q=="transport=tcp"),"Неверный ICE transport");
            ensure!(!host.is_empty() && host.chars().all(|c|c.is_ascii_alphanumeric() || ".-:[]".contains(c)),"Неверное имя ICE узла");
            if scheme.starts_with("turn") {has_turn=true;ensure!(!server.username.is_empty() && !server.credential.is_empty(),"TURN требует имя и пароль");}
        }
    }
    ensure!(!relay_only || has_turn,"Для режима TURN нужен хотя бы один TURN узел");Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Controls { pub mic:bool, pub deafened:bool, pub camera:bool, pub screen:bool }

#[derive(Clone, Debug, Serialize)]
pub struct ActiveCall { pub room:String, pub channel:String, pub session:String }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MediaPacket {
    pub version:u8, pub id:String, pub channel:String, pub session:String,
    pub sent_at:u64, pub payload:MediaPayload,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag="kind",rename_all="snake_case")]
pub enum MediaPayload {
    Presence { name:String, controls:Controls, #[serde(default)] addresses:Vec<String> },
    Signal { target_session:String, data:Value },
    Leave,
}

struct RemoteCall {
    room:String, channel:String, session:String, name:String, controls:Controls,
    seen:Instant,
    last_sent:u64,
}

pub struct Calls {
    pub active:Option<ActiveCall>, pub controls:Controls, pub ice_servers:Vec<IceServer>,pub relay_only:bool,pub media_route:String,
    peers:BTreeMap<PeerId,RemoteCall>, replay:VecDeque<(PeerId,String)>,
    retired:BTreeMap<PeerId,VecDeque<(String,Instant)>>,
    heartbeat:Instant,
}

impl Default for Calls {
    fn default()->Self { Self { active:None,controls:Controls::default(),ice_servers:vec![],relay_only:false,media_route:"p2p".into(),peers:BTreeMap::new(),replay:VecDeque::new(),retired:BTreeMap::new(),heartbeat:Instant::now() } }
}

impl Calls {
    pub fn join(&mut self,room:String,channel:String)->Result<String> {
        ensure!(self.peers.values().filter(|p|p.room==room && p.channel==channel && p.seen.elapsed()<Duration::from_secs(12)).count()<MAX_CALL_PEERS,"В комнате уже8 участников");
        let session=uuid::Uuid::new_v4().to_string();
        self.active=Some(ActiveCall {room,channel,session:session.clone()});
        self.controls=Controls::default();self.heartbeat=Instant::now();Ok(session)
    }
    pub fn heartbeat(&mut self) { self.heartbeat=Instant::now(); }
    pub fn expired(&self)->bool { self.active.is_some() && self.heartbeat.elapsed()>Duration::from_secs(12) }
    pub fn disconnect(&mut self,peer:&PeerId) { self.peers.remove(peer); }
    pub fn prune(&mut self) {
        self.peers.retain(|_,p|p.seen.elapsed()<Duration::from_secs(12));
        self.retired.retain(|_,sessions|{sessions.retain(|(_,at)|at.elapsed()<Duration::from_secs(120));!sessions.is_empty()});
    }
    fn retire(&mut self,peer:PeerId,session:String) {
        if !self.retired.contains_key(&peer) && self.retired.len()>=128 {return;}
        let sessions=self.retired.entry(peer).or_default();
        if !sessions.iter().any(|(s,_)|*s==session) {sessions.push_back((session,Instant::now()));}
        while sessions.len()>16 {sessions.pop_front();}
    }
    pub fn packet(&self,payload:MediaPayload)->Result<MediaPacket> {
        let active=self.active.as_ref().context("Вы не в звонке")?;
        Ok(MediaPacket { version:1,id:uuid::Uuid::new_v4().to_string(),channel:active.channel.clone(),session:active.session.clone(),sent_at:crate::model::now_ms(),payload })
    }
    pub fn presence(&self,name:&str)->Result<MediaPacket> { self.packet(MediaPayload::Presence { name:name.into(),controls:self.controls.clone(),addresses:vec![] }) }
    pub fn target(&self,peer:&PeerId,session:&str)->bool {
        let Some(active)=&self.active else {return false;};
        self.peers.get(peer).is_some_and(|p|p.room==active.room && p.channel==active.channel && p.session==session && p.seen.elapsed()<Duration::from_secs(12))
    }
    /// Renew only an existing live membership after the engine has authenticated
    /// and delivered a datagram for this exact room and both call sessions.
    /// Traffic cannot admit a peer, change sessions, or revive an expired peer.
    pub fn media_activity(&mut self, peer:&PeerId, room:&str, local_session:&str, remote_session:&str)->bool {
        let Some(active)=&self.active else {return false;};
        if active.room!=room || active.session!=local_session || !self.target(peer,remote_session) {return false;}
        let Some(remote)=self.peers.get_mut(peer) else {return false;};
        remote.seen=Instant::now();true
    }
    pub fn participants(&self)->Vec<Value> {
        let Some(active)=&self.active else {return vec![];};
        self.peers.iter().filter(|(_,p)|p.room==active.room && p.channel==active.channel && p.seen.elapsed()<Duration::from_secs(12))
            .map(|(peer,p)|json!({"peer":peer.to_string(),"name":p.name,"session":p.session,"mic":p.controls.mic,"deafened":p.controls.deafened,"camera":p.controls.camera,"screen":p.controls.screen})).collect()
    }
    /// Caller has already verified Noise peer identity, group AEAD and channel.
    pub fn ingest(&mut self,peer:PeerId,room:&str,packet:MediaPacket)->Result<Option<Value>> {
        ensure!(packet.version==1,"Версия медиапротокола не поддерживается");
        uuid::Uuid::parse_str(&packet.id)?;
        ensure!(uuid::Uuid::parse_str(&packet.session)?.to_string()==packet.session,"Сессия должна быть каноническим UUID");
        ensure!(crate::model::now_ms().abs_diff(packet.sent_at)<60_000,"Просроченная сигнализация");
        ensure!(!self.replay.iter().any(|(p,id)|*p==peer && *id==packet.id),"Повтор сигнала");
        ensure!(!self.retired.get(&peer).is_some_and(|s|s.iter().any(|(id,at)|*id==packet.session && at.elapsed()<Duration::from_secs(120))),"Сессия участника уже завершена");
        if let Some(previous)=self.peers.get(&peer) {
            ensure!(previous.session==packet.session || packet.sent_at>previous.last_sent,"Сигнал старой сессии участника");
            if matches!(&packet.payload,MediaPayload::Presence {..}) {ensure!(packet.sent_at>=previous.last_sent,"Устаревшее присутствие участника");}
        }
        let matching=self.active.as_ref().is_some_and(|c|c.room==room && c.channel==packet.channel);
        let event=match packet.payload {
            MediaPayload::Presence { name,controls,.. }=>{
                ensure!(!name.trim().is_empty() && name.chars().count()<=40 && !name.chars().any(char::is_control),"Неверное имя участника");
                self.upsert(peer,room,&packet.channel,&packet.session,name,controls,matching,packet.sent_at)?;None
            },
            MediaPayload::Leave=>{
                if self.peers.get(&peer).is_some_and(|p|p.room==room && p.session==packet.session) {self.peers.remove(&peer);}
                self.retire(peer,packet.session.clone());None
            },
            MediaPayload::Signal {target_session,data}=>{
                ensure!(matching,"Сигнал другого голосового канала");
                ensure!(self.active.as_ref().is_some_and(|c|c.session==target_session),"Сигнал старого звонка");
                validate_signal(&data)?;
                if !self.target(&peer,&packet.session) {
                    // Presence and the first offer use independent substreams.
                    // An authenticated offer may legitimately arrive first.
                    self.upsert(peer,room,&packet.channel,&packet.session,"Участник".into(),Controls::default(),true,packet.sent_at)?;
                }
                Some(json!({"type":"signal","from":peer.to_string(),"session":packet.session,"target_session":target_session,"data":data}))
            },
        };
        self.replay.push_back((peer,packet.id));if self.replay.len()>512 {self.replay.pop_front();}Ok(event)
    }
    fn upsert(&mut self,peer:PeerId,room:&str,channel:&str,session:&str,name:String,controls:Controls,matching:bool,sent_at:u64)->Result<()> {
        let already_here=self.peers.get(&peer).is_some_and(|p|p.room==room && p.channel==channel && p.seen.elapsed()<Duration::from_secs(12));
        if matching && !already_here {ensure!(self.participants().len()<MAX_CALL_PEERS-1,"Комната заполнена");}
        if !self.peers.contains_key(&peer) {
            ensure!(self.peers.len()<64,"Лимит активных медиапиров");
        }
        let last_sent=self.peers.get(&peer).map_or(sent_at,|p|p.last_sent.max(sent_at));
        if let Some(old)=self.peers.get(&peer).filter(|p|p.session!=session).map(|p|p.session.clone()) {self.retire(peer,old);}
        self.peers.insert(peer,RemoteCall {room:room.into(),channel:channel.into(),session:session.into(),name,controls,seen:Instant::now(),last_sent});Ok(())
    }
}

pub fn validate_signal(data:&Value)->Result<()> {
    ensure!(serde_json::to_vec(data)?.len()<=MAX_SIGNAL_BYTES,"Слишком большой сигнал");
    let object=data.as_object().context("Сигнал должен быть объектом")?;
    ensure!(object.len()==1,"Неверные поля сигнала");
    if let Some(description)=object.get("description") {
        ensure!(description.as_object().is_some_and(|o|o.len()==2 && o.keys().all(|k|k=="type" || k=="sdp")),"Лишние поля SDP");
        let kind=description.get("type").and_then(Value::as_str).context("Нет типа SDP")?;
        let sdp=description.get("sdp").and_then(Value::as_str).context("Нет SDP")?;
        ensure!(["offer","answer"].contains(&kind) && !sdp.is_empty() && sdp.len()<=65_536,"Неверный SDP");
    } else if let Some(candidate)=object.get("candidate") {
        if !candidate.is_null() {
            ensure!(candidate.as_object().is_some_and(|o|o.keys().all(|k|["candidate","sdpMid","sdpMLineIndex","usernameFragment"].contains(&k.as_str()))),"Лишние поля ICE");
            let value=candidate.get("candidate").and_then(Value::as_str).context("Нет ICE candidate")?;
            ensure!(value.len()<=4096,"Слишком длинный ICE candidate");
            for (field,limit) in [("sdpMid",64),("usernameFragment",256)] {
                ensure!(candidate.get(field).is_none_or(|v|v.is_null() || v.as_str().is_some_and(|s|s.len()<=limit)),"Неверный ICE атрибут");
            }
            ensure!(candidate.get("sdpMLineIndex").is_none_or(|v|v.is_null() || v.as_u64().is_some_and(|i|i<32)),"Неверный ICE mid");
        }
    } else {anyhow::bail!("Неизвестный тип сигнала");}Ok(())
}

pub fn validate_ice_servers(urls:&[String])->Result<()> {
    ensure!(urls.len()<=4,"Допустимо до4 STUN адресов");
    for url in urls {
        ensure!(url.len()<=256 && !url.chars().any(|c|c.is_control() || c.is_whitespace()) && !url.contains('@') && !url.contains('/') && !url.contains('#'),"Неверный STUN адрес");
        let address=url.strip_prefix("stun:").or_else(||url.strip_prefix("stuns:")).context("Разрешены только stun:/stuns: адреса")?;
        ensure!(!address.is_empty(),"Нет STUN сервера");
    }Ok(())
}

pub fn validate_peer_addresses(peer:PeerId,addresses:&[String])->Result<Vec<String>> {
    ensure!(addresses.len()<=16,"Слишком много адресов медиапира");
    addresses.iter().map(|value|{
        let address=crate::crypto::validate_address(value)?;
        ensure!(matches!(address.iter().last(),Some(libp2p::multiaddr::Protocol::P2p(p)) if p==peer),"Адрес другого PeerId");
        Ok(value.clone())
    }).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn peer()->PeerId {libp2p::identity::Keypair::generate_ed25519().public().to_peer_id()}
    fn presence(session:&str)->MediaPacket {MediaPacket {version:1,id:uuid::Uuid::new_v4().to_string(),channel:"voice".into(),session:session.into(),sent_at:crate::model::now_ms(),payload:MediaPayload::Presence {name:"Анна".into(),controls:Controls::default(),addresses:vec![]}}}
    #[test]
    fn delivered_media_renews_only_exact_live_call_membership() {
        let mut calls=Calls::default();let local=calls.join("room".into(),"voice".into()).unwrap();
        let remote=peer();let session=uuid::Uuid::new_v4().to_string();
        calls.ingest(remote,"room",presence(&session)).unwrap();
        calls.peers.get_mut(&remote).unwrap().seen=Instant::now()-Duration::from_secs(11);
        for (room,local_session,remote_session) in [("other",local.as_str(),session.as_str()),("room","old",session.as_str()),("room",local.as_str(),"old")] {
            assert!(!calls.media_activity(&remote,room,local_session,remote_session));
        }
        assert!(calls.media_activity(&remote,"room",&local,&session));
        assert!(calls.peers.get(&remote).unwrap().seen.elapsed()<Duration::from_secs(1));
        calls.peers.get_mut(&remote).unwrap().seen=Instant::now()-Duration::from_secs(13);
        assert!(!calls.media_activity(&remote,"room",&local,&session));calls.prune();
        assert!(!calls.media_activity(&remote,"room",&local,&session));assert!(calls.participants().is_empty());
        calls.ingest(remote,"room",presence(&session)).unwrap();
        let mut leave=presence(&session);leave.payload=MediaPayload::Leave;calls.ingest(remote,"room",leave).unwrap();
        assert!(!calls.media_activity(&remote,"room",&local,&session));
        assert!(!calls.media_activity(&peer(),"room",&local,&session));
    }
    #[test]
    fn old_call_signals_cannot_reopen_a_new_session() {
        let mut calls=Calls::default();let old=calls.join("room".into(),"voice".into()).unwrap();let remote=peer();let remote_session=uuid::Uuid::new_v4().to_string();
        calls.ingest(remote,"room",presence(&remote_session)).unwrap();calls.join("room".into(),"voice".into()).unwrap();
        let mut packet=presence(&remote_session);packet.payload=MediaPayload::Signal {target_session:old,data:json!({"description":{"type":"offer","sdp":"v=0"}})};
        assert!(calls.ingest(remote,"room",packet).is_err());
    }
    #[test]
    fn media_is_scoped_to_channel_and_stale_presence_expires() {
        let mut calls=Calls::default();calls.join("room".into(),"voice".into()).unwrap();let remote=peer();let session=uuid::Uuid::new_v4().to_string();let packet=presence(&session);
        calls.ingest(remote,"other-room",packet.clone()).unwrap();assert!(calls.participants().is_empty());
        let mut correct=packet;correct.id=uuid::Uuid::new_v4().to_string();calls.ingest(remote,"room",correct.clone()).unwrap();assert_eq!(calls.participants().len(),1);
        assert!(calls.ingest(remote,"room",correct).is_err());calls.peers.get_mut(&remote).unwrap().seen=Instant::now()-Duration::from_secs(13);calls.prune();assert!(calls.participants().is_empty());
    }
    #[test]
    fn media_bounds_and_explicit_stun_configuration() {
        assert!(validate_signal(&json!({"description":{"type":"offer","sdp":"x".repeat(65_537)}})).is_err());
        assert!(validate_signal(&json!({"candidate":{"candidate":"","sdpMLineIndex":99}})).is_err());
        assert!(validate_signal(&json!({"description":{"type":"offer","sdp":"v=0","padding":"x".repeat(90_000)}})).is_err());
        assert!(validate_ice_servers(&[]).is_ok());assert!(validate_ice_servers(&["stun:127.0.0.1:3478".into()]).is_ok());
        assert!(validate_ice_servers(&["https://example.com".into()]).is_err());assert!(validate_ice_servers(&["turn:example.com".into()]).is_err());
    }
    #[test]
    fn delayed_old_presence_cannot_replace_the_new_remote_call() {
        let mut calls=Calls::default();calls.join("room".into(),"voice".into()).unwrap();
        let remote=peer();let old=presence(&uuid::Uuid::new_v4().to_string());calls.ingest(remote,"room",old.clone()).unwrap();
        let mut newer=presence(&uuid::Uuid::new_v4().to_string());newer.sent_at=old.sent_at+10;
        let session=newer.session.clone();calls.ingest(remote,"room",newer).unwrap();
        let mut delayed=old;delayed.id=uuid::Uuid::new_v4().to_string();assert!(calls.ingest(remote,"room",delayed).is_err());
        assert!(calls.target(&remote,&session));
    }
    #[test]
    fn overlay_presence_cannot_introduce_addresses_for_another_identity() {
        let origin=peer();let other=peer();let good=format!("/ip4/127.0.0.1/tcp/9000/p2p/{origin}");
        assert!(validate_peer_addresses(origin,std::slice::from_ref(&good)).is_ok());
        assert!(validate_peer_addresses(other,std::slice::from_ref(&good)).is_err());
        assert!(validate_peer_addresses(origin,&vec![good;17]).is_err());
        assert!(validate_peer_addresses(origin,&["https://example.invalid".into()]).is_err());
    }
    #[test]
    fn delayed_presence_after_leave_cannot_resurrect_a_retired_session() {
        let mut calls=Calls::default();calls.join("room".into(),"voice".into()).unwrap();let remote=peer();
        let original=presence(&uuid::Uuid::new_v4().to_string());calls.ingest(remote,"room",original.clone()).unwrap();
        let mut leave=original.clone();leave.id=uuid::Uuid::new_v4().to_string();leave.payload=MediaPayload::Leave;calls.ingest(remote,"room",leave).unwrap();
        let mut late=original.clone();late.id=uuid::Uuid::new_v4().to_string();assert!(calls.ingest(remote,"room",late).is_err());assert!(calls.participants().is_empty());
        let mut next=presence(&uuid::Uuid::new_v4().to_string());next.sent_at=original.sent_at+10;calls.ingest(remote,"room",next).unwrap();assert_eq!(calls.participants().len(),1);
    }
    #[test]
    fn older_presence_does_not_restore_outdated_capture_flags() {
        let mut calls=Calls::default();calls.join("room".into(),"voice".into()).unwrap();let remote=peer();
        let mut current=presence(&uuid::Uuid::new_v4().to_string());current.sent_at+=10;calls.ingest(remote,"room",current.clone()).unwrap();
        let mut old=current;old.id=uuid::Uuid::new_v4().to_string();old.sent_at-=5;
        if let MediaPayload::Presence {controls,..}=&mut old.payload {controls.camera=true;}
        assert!(calls.ingest(remote,"room",old).is_err());assert_eq!(calls.participants()[0]["camera"],false);
    }
    #[test]
    fn noncanonical_remote_sessions_never_enter_call_membership() {
        let mut calls=Calls::default();calls.join("room".into(),"voice".into()).unwrap();let remote=peer();
        let compact=uuid::Uuid::new_v4().simple().to_string();
        assert!(calls.ingest(remote,"room",presence(&compact)).is_err());
        assert!(calls.participants().is_empty());
    }
}
