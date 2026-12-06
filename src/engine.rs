use anyhow::{Context, Result, bail, ensure};
use futures::StreamExt;
use libp2p::{PeerId, Swarm, identity, gossipsub, mdns, request_response::{self, OutboundRequestId}, swarm::SwarmEvent};
use rand::RngCore;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::{collections::{BTreeMap, BTreeSet, HashMap, VecDeque}, io::{BufRead, Write}, path::PathBuf, sync::mpsc::{self, SyncSender}, time::{Duration, Instant}};
use crate::{audio::AudioEngine, contracts::*, crypto::{self, RoomSecret}, model::{Attachment, EventKind, RoomState, SignedEvent}, network::{self, Behaviour, BehaviourEvent, RequestBody, ResponseBody, WireRequest, WireResponse}, storage::Store};
use crate::{calls::{Calls,MediaCommand,MediaPacket,MediaPayload},media_bridge::Bridge};
use crate::auto_transport::{AutoTransport,AutoMode,AutoHint,AutoEvent,AutoRoute};

struct Pending { peer: PeerId, room: String, after: u64, nonce: [u8;16], started: Instant }
struct VoiceState { room: String, channel: String, session: String, sequence: u64, audio: AudioEngine }

struct Engine {
    store: Store, identity: identity::Keypair, nickname: String,
    theme: Appearance, last_room_opened: Option<RoomOpenResult>, last_room_open_failed: Option<RoomOpenFailure>, live_message_ids: VecDeque<String>,
    rooms: BTreeMap<String, RoomSecret>, events: BTreeMap<String, Vec<SignedEvent>>,
    swarm: Swarm<Behaviour>, tx: SyncSender<UiEvent>, lamport: u64,
    pending: HashMap<OutboundRequestId, Pending>, cursors: HashMap<(PeerId,String),u64>,
    voice: Option<VoiceState>, muted: bool, deafened: bool,
    presence: HashMap<(PeerId,String), (Option<String>,Instant)>,
    voice_sequence: HashMap<(PeerId,String), (String,u64,u64)>,
    rates: HashMap<PeerId,(Instant,u32)>, addresses: BTreeSet<String>, status: String,
    known_addresses: BTreeSet<String>,
    reconnect_round: usize,
    reconnect_tries: HashMap<PeerId,usize>,
    bridge:Bridge, calls:Calls,media_rates:HashMap<PeerId,(Instant,u32)>,
    options:network::Options,
    relay_listeners:HashMap<String,libp2p::core::transport::ListenerId>,
    routes:HashMap<libp2p::swarm::ConnectionId,ConnectionRoute>,
    tunnel:crate::rtc_tunnel::RtcTunnel,
    tunnel_contexts:HashMap<PeerId,String>,
    tunnel_pending:HashMap<OutboundRequestId,(PeerId,Instant)>,
    tunnel_rates:HashMap<PeerId,(Instant,usize,usize)>,
    tunnel_sent:u64,tunnel_received:u64,tunnel_sent_bytes:u64,tunnel_received_bytes:u64,
    join_started:HashMap<String,Instant>,
    room_synced:HashMap<(PeerId,String),Instant>,
    auto:AutoTransport,auto_status:String,auto_generation:u64,auto_last_hint:Option<AutoHint>,auto_events_open:bool,
    auto_proxies:HashMap<PeerId,(libp2p::Multiaddr,Instant)>,auto_routes:HashMap<(PeerId,usize),AutoRoute>,
    contact_generations:HashMap<(PeerId,String),u64>,native_tcp_port:u16,
}

pub fn start(path: PathBuf, port: u16) -> Result<EngineHandle> {
    start_with_options(path,port,network::Options::default())
}
pub fn start_with_options(path:PathBuf,port:u16,mut options:network::Options)->Result<EngineHandle> {
    // Fail synchronously for damaged/incompatible profiles; never silently replace identity.
    let store = Store::open(&path)?;
    let key = store.identity()?;
    let theme = store.appearance()?;
    if !options.auto_override {
        options.auto_mode=match store.meta("automatic_internet")?.as_deref() {Some(b"off")=>AutoMode::Disabled,Some(b"public")|None=>AutoMode::Public,_=>bail!("Повреждены настройки автоматического интернета")};
        if options.relay_server {options.auto_mode=AutoMode::Disabled;}
    }
    if options.relay_only {options.auto_mode=AutoMode::Disabled;}
    ensure!(!options.auto_relay_only || options.auto_mode==AutoMode::Public,"Проверка relay-only требует публичный автоматический режим");
    let auto_generation=store.meta("auto_generation")?.map(|v|serde_json::from_slice::<u64>(&v)).transpose()?.unwrap_or(0);
    if options.relays.is_empty() {if let Some(value)=store.meta("relay_nodes")? {options.relays=serde_json::from_slice(&value)?;}}
    ensure!(options.relays.len()<=4,"Допустимо до4 узлов участников");
    for value in &options.relays {network::relay_base(value)?;}
    let rooms = store.rooms()?;
    let nickname = store.meta("nickname")?.and_then(|b| String::from_utf8(b).ok()).unwrap_or_else(|| "Участник".into());
    let (commands, rx) = tokio::sync::mpsc::channel(64);
    let (tx, events) = mpsc::sync_channel(8);
    let (bridge,listener)=Bridge::new()?;
    let media_commands=commands.clone();
    let worker=std::thread::Builder::new().name("volna-peer".into()).spawn(move || {
        let report = tx.clone();
        let run = || -> Result<()> {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            runtime.block_on(async {
                let server=bridge.clone();
                let media_report=tx.clone();
                let media_server=tokio::spawn(async move {if let Err(error)=server.serve(listener,media_commands).await {
                    let _=media_report.try_send(UiEvent::Notice(format!("Окно звонка недоступно: {error:#}")));
                }});
                let mut swarm = network::build(&key,port,&options)?;
                let auto=if options.auto_relay_only {AutoTransport::spawn_public_relay_only(&key).await?} else {AutoTransport::spawn(&key,options.auto_mode).await?};
                swarm.behaviour_mut().gate.auto_inbound=auto.expected_inbound.clone();
                let auto_events_open=options.auto_mode!=AutoMode::Disabled;
                let auto_status=match options.auto_mode {AutoMode::Disabled=>"Автоматический интернет выключен",AutoMode::Local=>"Локальная проверка: без внешних узлов",AutoMode::Public=>"Подготавливаю автоматическое интернет-подключение…"}.into();
                let mut history = BTreeMap::new(); let mut lamport = 0;
                for room in &rooms {
                    let events = store.events(room)?;
                    lamport = lamport.max(crate::model::local_sequence(&key.public().to_peer_id().to_string(),events.iter()));
                    history.insert(room.id().to_owned(),events);
                }
                let mut engine = Engine { store, identity:key, nickname, theme, last_room_opened:None, last_room_open_failed:None, live_message_ids:VecDeque::new(), rooms:rooms.into_iter().map(|r| (r.id().to_owned(),r)).collect(), events:history,
                    swarm,tx,lamport,pending:HashMap::new(),cursors:HashMap::new(),voice:None,muted:false,deafened:false,presence:HashMap::new(),voice_sequence:HashMap::new(),rates:HashMap::new(),addresses:BTreeSet::new(),status:"Готов к подключению".into(),known_addresses:BTreeSet::new(),reconnect_round:0,reconnect_tries:HashMap::new(),bridge,calls:Calls::default(),media_rates:HashMap::new(),options,relay_listeners:HashMap::new(),routes:HashMap::new(),
                    tunnel:crate::rtc_tunnel::RtcTunnel::new([])?,tunnel_contexts:HashMap::new(),tunnel_pending:HashMap::new(),tunnel_rates:HashMap::new(),tunnel_sent:0,tunnel_received:0,tunnel_sent_bytes:0,tunnel_received_bytes:0,join_started:HashMap::new(),room_synced:HashMap::new(),
                    auto,auto_status,auto_generation,auto_last_hint:None,auto_events_open,auto_proxies:HashMap::new(),auto_routes:HashMap::new(),contact_generations:HashMap::new(),native_tcp_port:0 };
                engine.update_auto_access()?;
                engine.reserve_relays();
                for address in engine.swarm.external_addresses() {engine.addresses.insert(address.clone().with(libp2p::multiaddr::Protocol::P2p(engine.identity.public().to_peer_id())).to_string());}
                for room in engine.rooms.values() {
                    engine.swarm.behaviour_mut().gossip.subscribe(&network::topic(room.id()))?;
                    engine.swarm.behaviour_mut().gossip.subscribe(&network::media_topic(room.id()))?;
                }
                let peers: Vec<_> = engine.rooms.values().flat_map(|r| r.peers.iter().cloned()).collect();
                for address in peers { let _ = engine.dial(&address); }
                let result=engine.run(rx).await;media_server.abort();result
            })
        };
        if let Err(error) = run() { let _ = report.try_send(UiEvent::Notice(format!("Сетевой узел остановлен: {error:#}"))); }
    })?;
    Ok(EngineHandle { commands,events,worker:Some(worker) })
}

impl Engine {
    fn refresh_local_interfaces(&mut self) {
        // Swarm has already updated its current listener map before emitting
        // New/Expired/Closed events. One IP can still have TCP/QUIC listeners.
        let ips=current_listener_ips(self.swarm.listeners());
        self.native_tcp_port=self.swarm.listeners().find_map(|address| {
            match address.iter().collect::<Vec<_>>().as_slice() {
                [libp2p::multiaddr::Protocol::Ip4(ip),libp2p::multiaddr::Protocol::Tcp(port)] if ip.is_loopback()=>Some(*port),
                _=>None,
            }
        }).unwrap_or(0);
        self.auto.set_local_listener(self.native_tcp_port);
        if self.tunnel.set_local_ips(ips).is_err() {
            self.leave_call();self.notice("Не удалось обновить локальные медиамаршруты. Подключитесь к звонку снова.");
        }
    }

    fn notice(&self, message: impl Into<String>) { let _ = self.tx.try_send(UiEvent::Notice(message.into())); }
    fn trace(&self, message: impl AsRef<str>) { if std::env::var_os("VOLNA_TRACE").is_some() { eprintln!("volna: {}",message.as_ref()); } }
    fn dial(&mut self, value: &str) -> Result<()> {
        let address = crypto::validate_address(value)?;
        if address.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::P2pCircuit)) {
            let base=network::relay_base(value)?.to_string();
            if !self.options.relays.contains(&base) && self.options.relays.len()<4 {self.options.relays.push(base);self.reserve_relays();}
        } else if self.options.relay_only {
            ensure!(self.options.relays.iter().any(|r|network::relay_base(r).ok().as_ref()==Some(&address)),"Прямые подключения отключены в диагностическом режиме");
        }
        if self.known_addresses.len()<256 { self.known_addresses.insert(value.into()); }
        self.swarm.dial(address)?; Ok(())
    }
    fn reserve_relays(&mut self) {
        self.swarm.behaviour_mut().gate.relay_peers=self.options.relays.iter().filter_map(|r|network::relay_base(r).ok()).filter_map(|a|match a.iter().last() {Some(libp2p::multiaddr::Protocol::P2p(p))=>Some(p),_=>None}).collect();
        for value in self.options.relays.clone() {
            if self.relay_listeners.contains_key(&value) {continue;}
            if let Ok(base)=network::relay_base(&value) {
                let address=base.with(libp2p::multiaddr::Protocol::P2pCircuit);
                if let Ok(listener)=self.swarm.listen_on(address) {self.relay_listeners.insert(value,listener);}
            }
        }
    }
    fn configure_network(&mut self,relays:Vec<String>)->Result<()> {
        ensure!(relays.len()<=4,"Допустимо до4 узлов участников");
        let relays:Vec<_>=relays.iter().map(|r|network::relay_base(r).map(|a|a.to_string())).collect::<Result<BTreeSet<_>>>()?.into_iter().collect();
        self.store.set_meta("relay_nodes",&serde_json::to_vec(&relays)?)?;
        let removed:Vec<_>=self.relay_listeners.iter().filter(|(r,_)|!relays.contains(r)).map(|(r,id)|(r.clone(),*id)).collect();
        for (r,id) in removed {self.relay_listeners.remove(&r);self.swarm.remove_listener(id);}
        self.options.relays=relays;self.reserve_relays();self.status="Список узлов обновлён. Ожидаю подтверждения маршрутов".into();Ok(())
    }
    fn network_view(&self)->NetworkView {
        let mut connection_routes:Vec<_>=self.routes.values().filter(|r|r.transport!="automatic").cloned().collect();
        let automatic:BTreeSet<_>=self.routes.values().filter(|r|r.transport=="automatic").filter_map(|r|r.peer.parse::<PeerId>().ok()).collect();
        for peer in automatic {
            let (path,relayed)=auto_route_state(self.auto_routes.iter().filter(|((p,_),_)|*p==peer).map(|(_,r)|r));
            connection_routes.push(ConnectionRoute {peer:peer.to_string(),address:format!("iroh:{} / {path}",self.contact_endpoint(peer)),relayed,transport:"automatic".into(),path:path.into()});
        }
        let reserved_relays=self.addresses.iter().filter(|a|a.contains("/p2p-circuit/")).filter_map(|a|network::relay_base(a).ok()).collect::<BTreeSet<_>>().len();
        let relayed_connections=connection_routes.iter().filter(|r|r.path=="relay").count();
        let direct_connections=connection_routes.iter().filter(|r|r.path=="direct").count();
        let mixed_connections=connection_routes.iter().filter(|r|r.path=="mixed").count();
        let status=if self.options.relay_server {"Узел помогает другим участникам"} else if reserved_relays>0 {"Запасные P2P маршруты готовы"} else if self.options.relays.is_empty() {"Прямое подключение. Добавьте доступный узел для сложного NAT"} else {"Подключаюсь к узлам участников"};
        NetworkView {relays:self.options.relays.clone(),reserved_relays,direct_connections,relayed_connections,status:status.into(),connection_routes,tunnel_sent:self.tunnel_sent,tunnel_received:self.tunnel_received,tunnel_sent_bytes:self.tunnel_sent_bytes,tunnel_received_bytes:self.tunnel_received_bytes,
            auto_enabled:self.options.auto_mode!=AutoMode::Disabled,auto_ready:self.auto_last_hint.is_some() && self.native_tcp_port!=0,auto_status:self.auto_status.clone(),auto_endpoint:self.auto_last_hint.as_ref().map(|h|h.endpoint.id.to_string()).unwrap_or_default(),auto_mode:match self.options.auto_mode {AutoMode::Disabled=>"off",AutoMode::Local=>"local",AutoMode::Public=>"public"}.into(),mixed_connections}
    }
    fn room_connection(&self,room:&RoomSecret,state:&RoomState)->ConnectionView {
        let synchronized=self.room_synced.iter().any(|((peer,id),at)|id==room.id() && at.elapsed()<Duration::from_secs(20) && self.swarm.is_connected(peer));
        let pending=self.pending.values().any(|p|p.room==room.id());
        let phase=if synchronized {"ready"} else if self.options.auto_mode!=AutoMode::Disabled && self.auto_last_hint.is_none() {"preparing"} else if pending && self.swarm.connected_peers().next().is_some() {"syncing"}
            else if self.join_started.get(room.id()).is_some_and(|at|at.elapsed()<Duration::from_secs(45)) {"connecting"}
            else if state.channels.is_empty() {"stale"}
            else if state.members.len()<=1 && room.descriptor.body.owner==self.identity.public().to_peer_id().to_string() {"waiting"} else {"offline"};
        let detail=match phase {
            "preparing"=>"Подготавливаю приглашение. Дождитесь автоматического подключения к сети.",
            "ready"=>"Связь установлена. Можно общаться и звонить.",
            "syncing"=>"Проверяю участников и загружаю историю…",
            "connecting"=>"Подключаюсь по приглашению. Другому участнику нужно держать Volna открытой.",
            "stale"=>"Связь пока не установлена. Попросите участника открыть Volna или прислать новое приглашение.",
            "waiting"=>"Сообщество создано. Скопируйте приглашение и отправьте другу.",
            _=>"Участники сейчас недоступны. История сохранена; связь восстановится автоматически.",
        };
        ConnectionView {phase:phase.into(),detail:detail.into(),can_call:state.channels.iter().any(|c|c.kind==ChannelKind::Voice),can_retry:!synchronized && phase!="preparing"}
    }
    fn update_auto_access(&self)->Result<()> {
        let receiver=self.identity.public().to_peer_id().to_string();
        self.auto.set_access_tokens(self.rooms.values().map(|r|r.access_token(&receiver)).collect())
    }
    fn contact_endpoint(&self,peer:PeerId)->String {
        identity::PublicKey::try_decode_protobuf(peer.as_ref().digest()).ok()
            .and_then(|p|p.try_into_ed25519().ok()).map(|p|hex::encode(p.to_bytes())).unwrap_or_else(||peer.to_string())
    }
    fn refresh_auto_hint(&mut self) {
        let current=self.auto.hint();
        if current==self.auto_last_hint {return;}
        if current.is_some() {
            let Some(generation)=self.auto_generation.checked_add(1) else {self.notice("Счётчик контактов исчерпан");return;};
            if self.store.set_meta("auto_generation",&serde_json::to_vec(&generation).unwrap_or_default()).is_err() {self.notice("Не удалось сохранить обновление контакта");return;}
            self.auto_generation=generation;
            self.auto_status=if self.options.auto_mode==AutoMode::Local {"Локальная проверка: приглашение готово, внешняя сеть выключена"} else {"Приглашение для интернета подготовлено. Маршрут выбирается автоматически"}.into();
        }
        self.auto_last_hint=current;self.announce();
    }
    fn learn_auto_contact(&mut self,peer:PeerId,room_id:&str,generation:u64,hint:AutoHint)->Result<()> {
        crate::auto_transport::validate_hint(&hint)?;
        ensure!(hint.peer==peer.to_string() && generation>0,"Контакт другого участника");
        let key=(peer,room_id.to_owned());
        if self.contact_generations.get(&key).is_some_and(|prior|generation<=*prior) {return Ok(());}
        let mut room=self.rooms.get(room_id).context("Неизвестное сообщество")?.clone();
        let changed=!room.internet.iter().any(|h|h==&hint);
        if changed {
            room.internet.retain(|h|h.peer!=hint.peer);
            if room.internet.len()>=4 {room.internet.remove(0);}
            room.internet.push(hint);self.store.save_room(&room)?;self.rooms.insert(room_id.into(),room);
        }
        let rooms=&self.rooms;
        self.contact_generations.retain(|(peer,room),_|rooms.get(room).is_some_and(|r|r.internet.iter().any(|h|h.peer==peer.to_string())));
        self.contact_generations.insert(key,generation);Ok(())
    }
    fn reconnect_automatic(&mut self) {
        if self.options.auto_mode==AutoMode::Disabled || self.native_tcp_port==0 {return;}
        let local=self.identity.public().to_peer_id();
        let mut contacts:BTreeMap<PeerId,(AutoHint,[u8;32])>=BTreeMap::new();
        for room in self.rooms.values() {for hint in &room.internet {
            if let Ok(peer)=hint.peer.parse::<PeerId>() {if peer!=local {contacts.insert(peer,(hint.clone(),room.access_token(&hint.peer)));}}
        }}
        let contacts:Vec<_>=contacts.into_iter().collect();
        for offset in 0..contacts.len().min(32) {
            let (peer,(hint,token))=&contacts[self.reconnect_round.wrapping_mul(32).wrapping_add(offset)%contacts.len()];
            let peer=*peer;
            if self.swarm.is_connected(&peer) {continue;}
            if self.auto_proxies.len()>=32 && !self.auto_proxies.contains_key(&peer) {
                let old=self.auto_proxies.iter().filter(|(p,(_,at))|!self.swarm.is_connected(p) && at.elapsed()>Duration::from_secs(15)).min_by_key(|(_,(_,at))|*at).map(|(p,_)|*p);
                if let Some(old)=old {self.auto.remove_proxy(&old);self.auto_proxies.remove(&old);} else {continue;}
            }
            if let Ok(address)=self.auto.dial(hint,*token) {
                self.auto_proxies.entry(peer).or_insert_with(||(address.clone(),Instant::now()));
                let opts=libp2p::swarm::dial_opts::DialOpts::peer_id(peer)
                    .condition(libp2p::swarm::dial_opts::PeerCondition::DisconnectedAndNotDialing).addresses(vec![address]).build();
                let _=self.swarm.dial(opts);
            }
        }
    }
    fn is_automatic_route(&self,peer:PeerId,endpoint:&libp2p::core::ConnectedPoint)->bool {
        let address=endpoint.get_remote_address();
        if !address.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::Ip4(ip) if ip.is_loopback())) {return false;}
        let port=address.iter().find_map(|p|match p {libp2p::multiaddr::Protocol::Tcp(p)=>Some(p),_=>None});
        match endpoint {
            libp2p::core::ConnectedPoint::Dialer {..}=>self.auto_proxies.get(&peer).is_some_and(|(a,_)|a.iter().any(|p|matches!(p,libp2p::multiaddr::Protocol::Tcp(p) if Some(p)==port))),
            libp2p::core::ConnectedPoint::Listener {..}=>self.auto.expected_inbound.read().ok().is_some_and(|map|port.is_some_and(|port|map.get(&port)==Some(&peer))),
        }
    }
    async fn set_auto_network(&mut self,enabled:bool)->Result<()> {
        ensure!(self.calls.active.is_none() && self.voice.is_none(),"Выйдите из звонка перед изменением интернета");
        ensure!(!self.options.relay_only || !enabled,"Диагностический circuit-only режим не допускает другой транспорт");
        let mode=if enabled {AutoMode::Public} else {AutoMode::Disabled};
        self.store.set_meta("automatic_internet",if enabled {b"public"} else {b"off"})?;
        if self.options.auto_mode==mode {return Ok(());}
        self.auto.shutdown().await;
        self.options.auto_mode=AutoMode::Disabled;self.auto_last_hint=None;self.auto_events_open=false;self.auto_proxies.clear();self.auto_routes.clear();
        self.auto_status="Автоматический транспорт выключен. При необходимости включите его снова".into();
        let auto=tokio::time::timeout(Duration::from_secs(5),async {
            if enabled && self.options.auto_relay_only {AutoTransport::spawn_public_relay_only(&self.identity).await} else {AutoTransport::spawn(&self.identity,mode).await}
        }).await.context("Автоподключение не открылось вовремя")??;
        auto.set_local_listener(self.native_tcp_port);
        auto.set_access_tokens(self.rooms.values().map(|r|r.access_token(&self.identity.public().to_peer_id().to_string())).collect())?;
        self.swarm.behaviour_mut().gate.auto_inbound=auto.expected_inbound.clone();
        self.auto=auto;self.options.auto_mode=mode;self.auto_events_open=enabled;
        self.auto_status=if enabled {"Подготавливаю интернет-приглашение…"} else {"Автоматический интернет выключен"}.into();
        self.reconnect_automatic();Ok(())
    }
    fn advertised_addresses(&self)->Vec<String> {
        let mut values:Vec<_>=self.addresses.iter().filter(|a|!self.options.relay_only || a.contains("/p2p-circuit/")).cloned().collect();
        values.sort_by_key(|a|(!a.contains("/p2p-circuit/"),a.contains("/127.0.0.1/"),a.clone()));values.truncate(16);values
    }
    fn reconnect(&mut self) {
        self.reconnect_automatic();
        let mut addresses:BTreeMap<PeerId,Vec<libp2p::Multiaddr>>=BTreeMap::new();
        for value in &self.known_addresses {
            let Ok(address)=crypto::validate_address(&value) else { continue; };
            let Some(libp2p::multiaddr::Protocol::P2p(peer))=address.iter().last() else {continue;};
            if self.options.relay_only && !value.contains("/p2p-circuit/") {continue;}
            addresses.entry(peer).or_default().push(address);
        }
        for (peer,values) in &mut addresses {
            for relay in &self.options.relays {
                if let Ok(base)=network::relay_base(relay) {
                    if !matches!(base.iter().last(),Some(libp2p::multiaddr::Protocol::P2p(p)) if p==*peer) {
                        let address=network::circuit(&base,*peer);if !values.contains(&address) {values.push(address);}
                    }
                }
            }
        }
        let peers:Vec<_>=addresses.into_iter().collect();
        let mut attempts=0;
        for offset in 0..peers.len() {
            let (peer,addresses)=&peers[self.reconnect_round.wrapping_mul(32).wrapping_add(offset)%peers.len()];
            if !self.swarm.is_connected(peer) && attempts<32 {
                let index=next_address_index(&mut self.reconnect_tries,*peer,addresses.len());
                let _=self.swarm.dial(addresses[index].clone());attempts+=1;
            }
        }
        self.reconnect_round=self.reconnect_round.wrapping_add(1);
    }
    fn state(&self, room: &str) -> Result<RoomState> { Ok(RoomState::build(self.rooms.get(room).context("Сообщество не найдено")?, self.events.get(room).map(Vec::as_slice).unwrap_or_default())) }
    fn snapshot(&self) {
        self.publish_media();
        let mut rooms = vec![];
        for secret in self.rooms.values() {
            let state = RoomState::build(secret,self.events.get(secret.id()).map(Vec::as_slice).unwrap_or_default());
            let mut invite = secret.clone();
            // Explicit invites carry currently reachable local interfaces and authenticated peer IDs.
            invite.peers = self.advertised_addresses();
            if let Some(contact)=&self.auto_last_hint {
                invite.peers.clear();invite.internet=vec![contact.clone()];
                let mut backups:Vec<_>=secret.internet.iter().filter(|h|h.peer!=contact.peer).cloned().collect();
                backups.sort_by_key(|h|h.peer.parse::<PeerId>().ok().is_none_or(|peer|!self.swarm.is_connected(&peer) || !self.room_synced.get(&(peer,secret.id().to_owned())).is_some_and(|at|at.elapsed()<Duration::from_secs(20))));
                invite.internet.extend(backups.into_iter().take(3));
                while invite.invite().is_err() && invite.internet.len()>1 {invite.internet.pop();}
            }
            let connection=self.room_connection(secret,&state);
            let mut messages = state.messages;
            for value in messages.values_mut() { if value.len() > 500 { value.drain(..value.len()-500); } }
            let prepared=if self.options.auto_mode==AutoMode::Disabled {!invite.peers.is_empty()} else {self.auto_last_hint.is_some() && self.native_tcp_port!=0};
            let encoded=if prepared {invite.invite().unwrap_or_default()} else {String::new()};
            rooms.push(RoomView { id:secret.id().into(),name:secret.descriptor.body.name.clone(),owner:secret.descriptor.body.owner.clone(),channels:state.channels,members:state.members.into_values().collect(),messages,invite:encoded,connection });
        }
        let view = ViewState { theme:self.theme,room_opened:self.last_room_opened.clone(),room_open_failed:self.last_room_open_failed.clone(),live_message_ids:self.live_message_ids.iter().cloned().collect(),local_peer:self.identity.public().to_peer_id().to_string(), nickname:self.nickname.clone(), rooms,
            connected_peers:self.swarm.connected_peers().map(ToString::to_string).collect(), addresses:self.advertised_addresses(), status:self.status.clone(),voice:self.calls.active.as_ref().map(|v|(v.room.clone(),v.channel.clone())).or_else(||self.voice.as_ref().map(|v| (v.room.clone(),v.channel.clone()))),muted:self.muted,deafened:self.deafened,media_url:self.bridge.url(),call_participants:self.calls.participants(),network:self.network_view() };
        let _ = self.tx.try_send(UiEvent::Snapshot(view));
    }
    fn local_event(&mut self, room_id: &str, kind: EventKind) -> Result<String> {
        let room = self.rooms.get(room_id).context("Сообщество не найдено")?;
        let next = self.lamport.checked_add(1).context("Счётчик переполнен")?;
        let event = SignedEvent::create(room_id.into(),self.nickname.clone(),next,kind,&self.identity)?;
        event.verify(room)?;
        let mut trial = self.events.get(room_id).cloned().unwrap_or_default(); trial.push(event.clone());
        ensure!(RoomState::build(room,&trial).applied.contains(&event.body.id), "Действие недоступно: проверьте автора, владельца и канал");
        let wire = event.encrypt(room)?;
        self.store.insert(room,&event,&wire)?;
        self.lamport = next;
        let id = event.body.id.clone();
        self.events.entry(room_id.into()).or_default().push(event);
        // A lack of online peers is an offline state, not a failed save. Sync retries later.
        let _ = self.swarm.behaviour_mut().gossip.publish(network::topic(room_id),wire);
        Ok(id)
    }
    fn receive_event(&mut self, room_id: &str, wire: &[u8], live_gossip: bool) -> Result<()> {
        let room = self.rooms.get(room_id).context("Неизвестное сообщество")?;
        let event = SignedEvent::decrypt(room,wire)?;
        if self.store.insert(room,&event,wire)? {
            if live_gossip && matches!(&event.body.kind, EventKind::Message {..}) {
                remember_live_message(&mut self.live_message_ids, event.body.id.clone());
            }
            // A restored old profile may recover its own newer signed events
            // from another replica. Only our own key may advance our sequence.
            if event.body.author==self.identity.public().to_peer_id().to_string() { self.lamport=self.lamport.max(event.body.lamport); }
            self.events.entry(room_id.into()).or_default().push(event);
        }
        Ok(())
    }
    fn command(&mut self, command: Command) -> Result<bool> {
        match command {
            Command::Shutdown => return Ok(false),
            Command::Refresh => {},
            Command::SetTheme {theme} => {
                // Publish only after the preference is durably accepted. This
                // does not change call state, device leases or network policy.
                self.store.set_appearance(theme)?;
                self.theme = theme;
            },
            Command::RetryConnection {room_id}=>{
                let addresses=self.rooms.get(&room_id).context("Сообщество не найдено")?.peers.clone();
                self.join_started.insert(room_id,Instant::now());
                for value in addresses {let _=self.dial(&value);}
                self.sync_all();
            },
            Command::SetAutoNetwork {..}=>bail!("Автоматический транспорт готовится"),
            Command::ConfigureNetwork {relays}=>self.configure_network(relays)?,
            Command::ImportNetwork {profile}=>{
                ensure!(profile.len()<=32*1024,"Профиль подключения слишком большой");
                ensure!(self.calls.active.is_none(),"Выйдите из звонка перед изменением сети");
                let config:network::ConnectionProfile=serde_json::from_str(&profile).context("Не удалось прочитать профиль подключения")?;
                ensure!(config.version==1,"Неизвестная версия профиля подключения");
                crate::calls::validate_ice_config(&config.ice_servers,config.relay_only)?;
                ensure!(["direct","p2p"].contains(&config.media_route.as_str()),"Неизвестный маршрут медиа");
                self.configure_network(config.relays)?;self.calls.ice_servers=config.ice_servers;self.calls.relay_only=config.relay_only;self.calls.media_route=config.media_route;
            },
            Command::OpenCall {request_id,room_id,channel_id}=>{
                ensure!(self.state(&room_id)?.channels.iter().any(|c|c.id==channel_id && c.kind==ChannelKind::Voice),"Голосовой канал не найден");
                self.voice=None; self.leave_call();
                let owner=self.bridge.native_host()?;
                let url=format!("{}&room={room_id}&channel={channel_id}&embedded=1&client={}",self.bridge.url(),owner.client_id);
                self.tx.try_send(UiEvent::OpenCall {request_id,room_id,channel_id,url,owner})
                    .map_err(|_|anyhow::anyhow!("Интерфейс звонка недоступен. Повторите вход."))?;
                self.status="Комната звонка открывается в Volna".into();
            },
            Command::Media {authority,command,reply}=>{
                if !self.bridge.authorize_command(&authority,&command) {
                    let _=reply.send(Err("Медиапанель уже закрыта или заменена".into()));return Ok(true);
                }
                if reply.is_closed() && !matches!(&command,MediaCommand::Leave) {return Ok(true);}
                let result=self.media_command(command).map_err(|e|format!("{e:#}"));
                self.publish_media();let _=reply.send(result);
            },
            Command::CreateCommunity { name, request_id } => {
                validate_room_request_id(&request_id)?;
                ensure!(self.rooms.len() < 32, "Лимит: 32 сообщества");
                let room = RoomSecret::create(name,&self.identity)?; let id = room.id().to_owned();
                self.store.save_room(&room)?; self.rooms.insert(id.clone(),room);
                self.update_auto_access()?;
                self.swarm.behaviour_mut().gossip.subscribe(&network::topic(&id))?;
                self.swarm.behaviour_mut().gossip.subscribe(&network::media_topic(&id))?;
                self.local_event(&id,EventKind::Join)?;
                for (name,kind) in [("общий",ChannelKind::Text),("объявления",ChannelKind::Text),("Гостиная",ChannelKind::Voice)] {
                    self.local_event(&id,EventKind::ChannelCreate { id:uuid::Uuid::new_v4().to_string(),name:name.into(),kind })?;
                }
                self.status = "Сообщество создано. Передайте приглашение друзьям".into();
                self.last_room_open_failed = None;
                self.last_room_opened = Some(RoomOpenResult {request_id,room_id:id});
            },
            Command::Join { invite, request_id } => {
                validate_room_request_id(&request_id)?;
                let mut room = RoomSecret::from_invite(&invite)?;
                ensure!(self.rooms.len() < 32 || self.rooms.contains_key(room.id()), "Лимит: 32 сообщества");
                if let Some(previous)=self.rooms.get(room.id()) {
                    let mut merged=previous.internet.iter().filter(|h|h.peer.parse::<PeerId>().ok().is_some_and(|p|self.swarm.is_connected(&p))).cloned().collect::<Vec<_>>();
                    for hint in room.internet.iter().chain(previous.internet.iter()) {if merged.len()<4 && !merged.iter().any(|h|h.peer==hint.peer) {merged.push(hint.clone());}}
                    room.internet=merged;
                }
                let id = room.id().to_owned(); let peers = room.peers.clone();
                self.join_started.insert(id.clone(),Instant::now());
                self.store.save_room(&room)?; self.rooms.insert(id.clone(),room);
                self.contact_generations.retain(|(_,room),_|room!=&id);
                self.update_auto_access()?;self.reconnect_automatic();
                self.swarm.behaviour_mut().gossip.subscribe(&network::topic(&id))?;
                self.swarm.behaviour_mut().gossip.subscribe(&network::media_topic(&id))?;
                self.local_event(&id,EventKind::Join)?;
                for address in peers { if let Err(e) = self.dial(&address) { self.notice(format!("Подключение: {e}")); } }
                self.cursors.retain(|(_,room),_| room != &id);
                self.sync_all(); self.status = "Приглашение принято. Ожидаю участников с историей".into();
                self.last_room_open_failed = None;
                self.last_room_opened = Some(RoomOpenResult {request_id,room_id:id});
            },
            Command::SetNickname { nickname } => {
                ensure!(!nickname.trim().is_empty() && nickname.chars().count() <= 40 && !nickname.chars().any(char::is_control), "Псевдоним: 1–40 символов");
                self.nickname = nickname.trim().into(); self.store.set_meta("nickname",self.nickname.as_bytes())?;
                for room in self.rooms.keys().cloned().collect::<Vec<_>>() { self.local_event(&room,EventKind::Join)?; }
            },
            Command::CreateChannel { room_id,name,kind } => { self.local_event(&room_id,EventKind::ChannelCreate { id:uuid::Uuid::new_v4().to_string(), name,kind })?; },
            Command::SendMessage { room_id,channel_id,text } => { self.local_event(&room_id,EventKind::Message { channel_id,text,attachment:None })?; },
            Command::EditMessage { room_id,message_id,text } => { self.local_event(&room_id,EventKind::Edit { message_id,text })?; },
            Command::DeleteMessage { room_id,message_id } => { self.local_event(&room_id,EventKind::Delete { message_id })?; },
            Command::React { room_id,message_id,emoji } => { self.local_event(&room_id,EventKind::Reaction { message_id,emoji })?; },
            Command::SetRole { room_id,peer_id,role } => { self.local_event(&room_id,EventKind::RoleSet { peer_id,role })?; },
            Command::SendFile { room_id,channel_id,path } => {
                // Open first and bound the read, including files that grow after metadata checks.
                let mut file = std::fs::File::open(&path)?;
                use std::io::Read;
                ensure!(file.metadata()?.is_file(), "Выберите обычный файл");
                let mut bytes = vec![]; (&mut file).take((crate::model::MAX_FILE_BYTES+1) as u64).read_to_end(&mut bytes)?;
                let attachment = Attachment::from_bytes(path.file_name().context("Нет имени файла")?.to_string_lossy().into_owned(),&bytes)?;
                self.local_event(&room_id,EventKind::Message { channel_id,text:String::new(),attachment:Some(attachment) })?;
            },
            Command::SaveFile { room_id,message_id,path } => {
                let state = self.state(&room_id)?;
                ensure!(state.messages.values().flatten().any(|m| m.id == message_id), "Сообщение удалено или недоступно");
                let attachment = self.events.get(&room_id).into_iter().flatten().find_map(|e| {
                    if e.body.id == message_id { if let EventKind::Message { attachment,.. } = &e.body.kind { return attachment.as_ref(); } } None
                }).context("Вложения нет")?;
                let bytes = attachment.bytes()?;
                let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).context("Файл уже существует или путь недоступен. Выберите новое имя")?;
                file.write_all(&bytes)?; file.sync_all()?; let _ = self.tx.try_send(UiEvent::Saved(path));
            },
            Command::JoinVoice { room_id,channel_id } => {
                ensure!(self.state(&room_id)?.channels.iter().any(|c| c.id == channel_id && c.kind == ChannelKind::Voice), "Голосовой канал не найден");
                self.voice = None;
                let mut audio = AudioEngine::start()?; audio.set_muted(self.muted); audio.set_deafened(self.deafened);
                self.voice = Some(VoiceState { room:room_id,channel:channel_id,session:uuid::Uuid::new_v4().to_string(),sequence:0,audio });
                self.announce();
            },
            Command::LeaveVoice => { self.voice = None; self.leave_call();self.announce(); },
            Command::SetMute(value) => { self.muted=value;self.calls.controls.mic=!value; if let Some(v)=&mut self.voice { v.audio.set_muted(value); }self.announce_call(); },
            Command::SetDeafen(value) => { self.deafened=value;self.calls.controls.deafened=value; if let Some(v)=&mut self.voice { v.audio.set_deafened(value); }self.announce_call(); },
            Command::Dial { address } => { self.dial(&address)?; },
        }
        self.snapshot(); Ok(true)
    }
    fn publish_media(&self) {
        let rooms:Vec<_>=self.rooms.values().map(|r|{
            let state=RoomState::build(r,self.events.get(r.id()).map(Vec::as_slice).unwrap_or_default());
            serde_json::json!({"id":r.id(),"name":r.descriptor.body.name,"channels":state.channels.iter().filter(|c|c.kind==ChannelKind::Voice).map(|c|serde_json::json!({"id":c.id,"name":c.name})).collect::<Vec<_>>()})
        }).collect();
        let status=if self.calls.active.is_some() {"Вы в комнате. Состояние медиасоединений показано на карточках участников."} else {"Выберите канал и подключитесь к звонку. Устройства включаются только по вашему действию."};
        self.bridge.publish(serde_json::json!({"theme":self.theme,"peer":self.identity.public().to_peer_id().to_string(),"name":self.nickname,"rooms":rooms,"call":self.calls.active,"participants":self.calls.participants(),"mic":self.calls.controls.mic,"deafened":self.calls.controls.deafened,"camera":self.calls.controls.camera,"screen":self.calls.controls.screen,"ice_servers":self.calls.ice_servers,"relay_only":self.calls.relay_only,"media_route":self.calls.media_route,"network":self.network_view(),"tunnel_stats":self.tunnel.stats(),"status":status}));
    }
    fn leave_call(&mut self) {
        if let Some(active)=self.calls.active.clone() {
            if let Ok(packet)=self.calls.packet(MediaPayload::Leave) {
                let _=self.broadcast_media(&active.room,&packet);
            }
        }
        self.calls.active=None;self.calls.controls=crate::calls::Controls::default();self.tunnel.clear();self.tunnel_contexts.clear();self.tunnel_pending.clear();self.tunnel_rates.clear();self.publish_media();
    }
    fn media_command(&mut self,command:MediaCommand)->Result<serde_json::Value> {
        match command {
            MediaCommand::Join {room,channel}=>{
                ensure!(self.state(&room)?.channels.iter().any(|c|c.id==channel && c.kind==ChannelKind::Voice),"Голосовой канал не найден");
                self.voice=None;self.leave_call();let session=self.calls.join(room,channel)?;
                self.muted=true;self.deafened=false;self.announce_call();self.publish_media();
                return Ok(serde_json::json!({"ok":true,"session":session}));
            },
            MediaCommand::Leave=>self.leave_call(),
            MediaCommand::Heartbeat=>self.calls.heartbeat(),
            MediaCommand::Controls {mic,deafened,camera,screen}=>{
                ensure!(self.calls.active.is_some(),"Вы не подключены к звонку");
                self.calls.controls=crate::calls::Controls {mic,deafened,camera,screen};self.muted=!mic;self.deafened=deafened;self.calls.heartbeat();self.announce_call();
            },
            MediaCommand::Signal {to,source_session,target_session,data}=>{
                ensure!(self.calls.active.as_ref().is_some_and(|c|c.session==source_session),"Сигнал завершённого локального звонка");
                crate::calls::validate_signal(&data)?;let peer:PeerId=to.parse()?;
                uuid::Uuid::parse_str(&target_session)?;
                ensure!(self.calls.target(&peer,&target_session),"Участник уже покинул этот звонок");
                let room=self.calls.active.as_ref().context("Вы не в звонке")?.room.clone();
                self.prepare_tunnel(peer,&room,&source_session,&target_session)?;
                if let Some(sdp)=data.pointer("/description/sdp").and_then(serde_json::Value::as_str) {self.tunnel.remember_local_sdp(&peer,&room,&source_session,&target_session,sdp)?;}
                if let Some(candidate)=data.pointer("/candidate/candidate").and_then(serde_json::Value::as_str) {self.tunnel.remember_local_candidate(&peer,&room,&source_session,&target_session,candidate)?;}
                let packet=self.calls.packet(MediaPayload::Signal {target_session,data})?;
                self.send_media(&peer,&room,&packet)?;
            },
            MediaCommand::IceServers {urls}=>{
                crate::calls::validate_ice_servers(&urls)?;ensure!(self.calls.active.is_none(),"Выйдите из звонка перед изменением STUN");self.calls.ice_servers=urls.into_iter().map(|u|crate::calls::IceServer {urls:vec![u],..Default::default()}).collect();self.calls.relay_only=false;
            },
            MediaCommand::IceConfig {servers,relay_only}=>{
                ensure!(self.calls.active.is_none(),"Выйдите из звонка перед изменением сети");crate::calls::validate_ice_config(&servers,relay_only)?;self.calls.ice_servers=servers;self.calls.relay_only=relay_only;
            },
            MediaCommand::MediaRoute {route}=>{
                ensure!(self.calls.active.is_none(),"Выйдите из звонка перед изменением маршрута");ensure!(["direct","p2p"].contains(&route.as_str()),"Неизвестный маршрут медиа");self.calls.media_route=route;
            },
        }
        Ok(serde_json::json!({"ok":true}))
    }
    fn media_wire(&self,room_id:&str,packet:&MediaPacket)->Result<WireRequest> {
        let room=self.rooms.get(room_id).context("Нет сообщества")?;
        let mut aad=b"volna/media/1/".to_vec();aad.extend(room.id().as_bytes());
        let plain=serde_json::to_vec(packet)?;ensure!(plain.len()<=128*1024,"Слишком большой медиасигнал");
        let sealed=crypto::seal(&room.key,&aad,&plain)?;
        Ok(WireRequest {room:room_id.into(),sealed})
    }
    fn gossip_media(&mut self,wire:&WireRequest)->Result<()> {
        let payload=network::MediaGossip {room:wire.room.clone(),sealed:STANDARD.encode(&wire.sealed)};
        self.swarm.behaviour_mut().gossip.publish(network::media_topic(&wire.room),serde_json::to_vec(&payload)?)?;Ok(())
    }
    fn send_media(&mut self,peer:&PeerId,room_id:&str,packet:&MediaPacket)->Result<()> {
        let wire=self.media_wire(room_id,packet)?;
        let direct=self.swarm.is_connected(peer);
        if direct {self.swarm.behaviour_mut().media.send_request(peer,wire.clone());}
        let routed=self.gossip_media(&wire);
        ensure!(direct || routed.is_ok(),"Участник сейчас недоступен через P2P сеть");Ok(())
    }
    fn broadcast_media(&mut self,room_id:&str,packet:&MediaPacket)->Result<()> {
        let wire=self.media_wire(room_id,packet)?;
        let _=self.gossip_media(&wire);
        let peers:Vec<_>=self.swarm.connected_peers().copied().collect();
        for peer in peers {self.swarm.behaviour_mut().media.send_request(&peer,wire.clone());}Ok(())
    }
    fn announce_call(&mut self) {
        let Some(active)=self.calls.active.clone() else {return;};
        let Ok(mut packet)=self.calls.presence(&self.nickname) else {return;};
        if let MediaPayload::Presence {addresses,..}=&mut packet.payload {*addresses=self.advertised_addresses();}
        let _=self.broadcast_media(&active.room,&packet);
    }
    fn media_request(&mut self,peer:PeerId,request:WireRequest)->Result<()> {
        ensure!(request.room.len()==64 && request.sealed.len()<=128*1024+28,"Размер медиасигнала");
        let room=self.rooms.get(&request.room).context("Неизвестное сообщество")?;
        let mut aad=b"volna/media/1/".to_vec();aad.extend(room.id().as_bytes());
        let packet:MediaPacket=serde_json::from_slice(&crypto::open(&room.key,&aad,&request.sealed)?)?;
        ensure!(self.state(room.id())?.channels.iter().any(|c|c.id==packet.channel && c.kind==ChannelKind::Voice),"Неизвестный голосовой канал");
        ensure!(self.media_rates.contains_key(&peer) || self.media_rates.len()<128,"Лимит отправителей сигнализации");
        let rate=self.media_rates.entry(peer).or_insert((Instant::now(),0));
        if rate.0.elapsed()>Duration::from_secs(1) {*rate=(Instant::now(),0);}
        rate.1+=1;ensure!(rate.1<=120,"Лимит сигнализации");
        let discovered=if let MediaPayload::Presence {addresses,..}=&packet.payload {
            crate::calls::validate_peer_addresses(peer,addresses)?
        } else {vec![]};
        let mut event=self.calls.ingest(peer,&request.room,packet)?;
        let mut candidate_events=Vec::new();
        for address in discovered {if self.known_addresses.len()<256 {self.known_addresses.insert(address);}}
        if let Some(event)=event.as_mut() {
            let local=self.calls.active.clone().context("Нет активного звонка")?;
            let remote=event.get("session").and_then(serde_json::Value::as_str).context("Нет сессии сигнала")?.to_owned();
            self.prepare_tunnel(peer,&local.room,&local.session,&remote)?;
            if self.calls.media_route=="p2p" {
                if let Some(candidate)=event.pointer("/data/candidate/candidate").and_then(serde_json::Value::as_str) {
                    // A normal granted microphone uses interface-bound WebRTC
                    // sockets on Windows. Offer our own local interface routes
                    // as well as loopback, without using any remote IP as a dial.
                    let mut rewritten=self.tunnel.rewrite_remote_candidates(&peer,&local.room,&local.session,&remote,candidate)?.into_iter();
                    let Some(first)=rewritten.next() else {return Ok(());};
                    event["data"]["candidate"]["candidate"]=serde_json::Value::String(first);
                    for candidate in rewritten {
                        let mut extra=event.clone();
                        extra["data"]["candidate"]["candidate"]=serde_json::Value::String(candidate);
                        candidate_events.push(extra);
                    }
                }
                if let Some(sdp)=event.pointer("/data/description/sdp").and_then(serde_json::Value::as_str) {
                    let rewritten=self.tunnel.rewrite_remote_sdp(&peer,&local.room,&local.session,&remote,sdp)?;
                    event["data"]["description"]["sdp"]=serde_json::Value::String(rewritten);
                }
            }
        }
        self.publish_media();if let Some(event)=event {self.bridge.push(event);}
        for event in candidate_events {self.bridge.push(event);}Ok(())
    }
    fn prepare_tunnel(&mut self,peer:PeerId,room:&str,local:&str,remote:&str)->Result<()> {
        self.tunnel.configure(peer,room,local,remote)?;self.tunnel_contexts.insert(peer,remote.into());Ok(())
    }
    fn tunnel_tick(&mut self) {
        let expired:Vec<_>=self.tunnel_contexts.iter().filter(|(p,s)|!self.calls.target(p,s)).map(|(p,_)|*p).collect();
        for peer in expired {self.tunnel.drop_peer(&peer);self.tunnel_contexts.remove(&peer);self.tunnel_rates.remove(&peer);}
        self.tunnel_pending.retain(|_,(_,at)|at.elapsed()<Duration::from_secs(3));
        let mut batches:BTreeMap<PeerId,network::TunnelRequest>=BTreeMap::new();
        for packet in self.tunnel.drain_outgoing() {
            if !self.calls.target(&packet.peer,&packet.remote_session) || !self.swarm.is_connected(&packet.peer) {continue;}
            if self.tunnel_pending.values().filter(|(p,_)|*p==packet.peer).count()>=4 {continue;}
            let request=batches.entry(packet.peer).or_insert_with(||network::TunnelRequest {room:packet.room.clone(),session:packet.local_session.clone(),target_session:packet.remote_session.clone(),datagrams:vec![]});
            request.datagrams.push(packet.bytes);
        }
        for (peer,request) in batches {
            self.tunnel_sent=self.tunnel_sent.saturating_add(request.datagrams.len() as u64);
            self.tunnel_sent_bytes=self.tunnel_sent_bytes.saturating_add(request.datagrams.iter().map(|b|b.len() as u64).sum());
            let id=self.swarm.behaviour_mut().tunnel.send_request(&peer,request);self.tunnel_pending.insert(id,(peer,Instant::now()));
        }
    }
    fn tunnel_request(&mut self,peer:PeerId,request:network::TunnelRequest)->Result<()> {
        let local=self.calls.active.as_ref().context("Нет активного звонка")?;
        ensure!(local.room==request.room && local.session==request.target_session && self.calls.target(&peer,&request.session),"Другой участник или сессия медиатуннеля");
        let size:usize=request.datagrams.iter().map(Vec::len).sum();
        ensure!(!request.datagrams.is_empty() && request.datagrams.len()<=32 && size<=48*1024 && request.datagrams.iter().all(|b|!b.is_empty()),"Лимит медиапакета");
        let session=local.session.clone();self.prepare_tunnel(peer,&request.room,&session,&request.session)?;
        ensure!(self.tunnel_rates.contains_key(&peer) || self.tunnel_rates.len()<8,"Лимит отправителей медиатуннеля");
        let rate=self.tunnel_rates.entry(peer).or_insert((Instant::now(),0,0));
        if rate.0.elapsed()>Duration::from_secs(1) {*rate=(Instant::now(),0,0);}
        rate.1+=request.datagrams.len();rate.2+=size;ensure!(rate.1<=2048 && rate.2<=2*1024*1024,"Лимит медиатрафика участника");
        for bytes in request.datagrams {
            let delivered=self.tunnel.forward_incoming(&peer,&request.room,&session,&request.session,&bytes)?;
            if delivered>0 {
                self.calls.media_activity(&peer,&request.room,&session,&request.session);
                self.tunnel_received=self.tunnel_received.saturating_add(1);self.tunnel_received_bytes=self.tunnel_received_bytes.saturating_add(bytes.len() as u64);
            }
        }
        Ok(())
    }
    fn send(&mut self, peer: &PeerId, room_id: &str, body: &RequestBody) -> Result<OutboundRequestId> {
        let room=self.rooms.get(room_id).context("Нет сообщества")?;
        let sealed=crypto::seal(&room.key,room.id().as_bytes(),&serde_json::to_vec(body)?)?;
        Ok(self.swarm.behaviour_mut().exchange.send_request(peer,WireRequest { room:room_id.into(),sealed }))
    }
    fn request_sync(&mut self, peer: PeerId, room: String) {
        if self.pending.len() >= 128 || self.pending.values().any(|p| p.room==room && p.peer==peer) { return; }
        let after=*self.cursors.get(&(peer,room.clone())).unwrap_or(&0);
        let mut nonce=[0;16]; rand::rngs::OsRng.fill_bytes(&mut nonce);
        if let Ok(id)=self.send(&peer,&room,&RequestBody::Sync { after,nonce }) {
            self.trace(format!("sync send {id:?} peer={peer} after={after}"));
            self.pending.insert(id,Pending { peer,room,after,nonce,started:Instant::now() });
        }
    }
    fn sync_all(&mut self) {
        // A substream negotiation can outlive the exchange worker's timeout.
        // Bound our entire single-flight interval, including negotiation.
        self.pending.retain(|_,p|p.started.elapsed()<Duration::from_secs(12));
        self.reconnect();
        let peers:Vec<_>=self.swarm.connected_peers().copied().collect();
        for peer in peers { for room in self.rooms.keys().cloned().collect::<Vec<_>>() { self.request_sync(peer,room); } }
    }
    fn announce(&mut self) {
        let peers:Vec<_>=self.swarm.connected_peers().copied().collect();
        for peer in peers { for room in self.rooms.keys().cloned().collect::<Vec<_>>() {
            let voice=self.voice.as_ref().filter(|v| v.room==room).map(|v| v.channel.clone());
            let contact=self.auto_last_hint.clone().map(|h|(self.auto_generation,h));
            let _=self.send(&peer,&room,&RequestBody::Presence { voice,contact });
        } }
    }
    fn voice_tick(&mut self) {
        let Some(voice)=&mut self.voice else { return; };
        if voice.audio.has_stream_error() { self.voice=None; self.notice("Аудиоустройство недоступно. Подключитесь к голосу заново"); return; }
        let Some(samples)=voice.audio.microphone() else { return; };
        voice.sequence=voice.sequence.saturating_add(1);
        let room=voice.room.clone(); let channel=voice.channel.clone();
        let packet=RequestBody::Voice { channel:channel.clone(),session:voice.session.clone(),sequence:voice.sequence,timestamp_ms:crate::model::now_ms(),samples };
        let peers:Vec<_>=self.presence.iter().filter(|((_,r),(v,t))| r==&room && v.as_ref()==Some(&channel) && t.elapsed()<Duration::from_secs(8)).map(|((p,_),_)| *p).take(16).collect();
        for peer in peers { let _=self.send(&peer,&room,&packet); }
    }
    fn request(&mut self, peer: PeerId, request: WireRequest) -> Result<WireResponse> {
        let rate=self.rates.entry(peer).or_insert((Instant::now(),0));
        if rate.0.elapsed()>Duration::from_secs(1) { *rate=(Instant::now(),0); }
        rate.1+=1; ensure!(rate.1<=80,"Лимит запросов");
        ensure!(request.room.len()==64 && request.sealed.len()<=16_000,"Размер запроса");
        let room=self.rooms.get(&request.room).context("Неизвестное сообщество")?.clone();
        let body:RequestBody=serde_json::from_slice(&crypto::open(&room.key,room.id().as_bytes(),&request.sealed)?)?;
        let response=match body {
            RequestBody::Sync { after,nonce } => {
                let (cursor,events,more)=self.store.page(room.id(),after)?;
                self.trace(format!("sync request peer={peer} after={after} cursor={cursor} count={}",events.len()));
                ResponseBody::Sync { nonce,cursor,more,events:events.into_iter().map(|e|STANDARD.encode(e)).collect() }
            },
            RequestBody::Presence { voice,contact } => {
                if let Some((generation,hint))=contact {self.learn_auto_contact(peer,room.id(),generation,hint)?;}
                if let Some(channel)=&voice { ensure!(self.state(room.id())?.channels.iter().any(|c| &c.id==channel && c.kind==ChannelKind::Voice),"Неизвестный голосовой канал"); }
                self.presence.insert((peer,room.id().into()),(voice,Instant::now())); ResponseBody::Ack
            },
            RequestBody::Voice { channel,session,sequence,timestamp_ms,samples } => {
                ensure!(samples.len()==crate::audio::FRAME_SAMPLES && session.len()==36 && sequence>0,"Неверный голосовой пакет");
                ensure!(crate::model::now_ms().abs_diff(timestamp_ms)<15_000,"Старый голосовой пакет");
                let prior=self.voice_sequence.entry((peer,room.id().into())).or_insert((session.clone(),0,0));
                ensure!((prior.0==session && sequence>prior.1) || (prior.0!=session && timestamp_ms>prior.2),"Повтор голосового пакета");
                *prior=(session,sequence,timestamp_ms);
                if let Some(voice)=&mut self.voice { if voice.room==room.id() && voice.channel==channel { voice.audio.play(&peer.to_string(),samples); } }
                ResponseBody::Ack
            },
        };
        Ok(WireResponse { sealed:crypto::seal(&room.key,room.id().as_bytes(),&serde_json::to_vec(&response)?)? })
    }
    fn response(&mut self, peer: PeerId, id: OutboundRequestId, response: WireResponse) -> Result<()> {
        let Some(pending)=self.pending.remove(&id) else { return Ok(()); };
        self.trace(format!("sync response {id:?} peer={peer} bytes={} age_ms={}",response.sealed.len(),pending.started.elapsed().as_millis()));
        ensure!(pending.peer==peer,"Подмена отправителя истории");
        // mDNS also discovers nodes from unrelated communities. Their empty
        // unavailable response is normal and carries no history or cursor.
        if response.sealed.is_empty() { return Ok(()); }
        let room=self.rooms.get(&pending.room).context("Нет сообщества")?;
        let body:ResponseBody=serde_json::from_slice(&crypto::open(&room.key,room.id().as_bytes(),&response.sealed)?)?;
        if let ResponseBody::Sync { nonce,cursor,more,events }=body {
            ensure!(nonce==pending.nonce && cursor>=pending.after && (!more || cursor>pending.after) && events.len()<=32 && events.iter().map(String::len).sum::<usize>()<=1_210_000,"Неверная страница истории");
            let wires=events.iter().map(|e|STANDARD.decode(e)).collect::<std::result::Result<Vec<_>,_>>()?;
            ensure!(wires.iter().map(Vec::len).sum::<usize>()<=900_000,"Размер страницы истории");
            for wire in wires { self.receive_event(&pending.room,&wire,false)?; }
            self.cursors.insert((peer,pending.room.clone()),cursor);
            if !more {self.room_synced.insert((peer,pending.room.clone()),Instant::now());}
            if more { self.request_sync(peer,pending.room); }
        }
        Ok(())
    }
    async fn run(&mut self, mut commands: tokio::sync::mpsc::Receiver<Command>) -> Result<()> {
        let mut tick=tokio::time::interval(Duration::from_millis(40));
        let mut sync=tokio::time::interval(Duration::from_secs(5));
        let mut snapshot=tokio::time::interval(Duration::from_millis(600));
        let mut media_tick=tokio::time::interval(Duration::from_secs(2));
        let mut tunnel_tick=tokio::time::interval(Duration::from_millis(10));
        tunnel_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        self.snapshot();
        loop {
            tokio::select! {
                command=commands.recv()=>match command {
                    Some(Command::SetAutoNetwork {enabled})=>{if let Err(error)=self.set_auto_network(enabled).await {self.notice(format!("{error:#}"));}self.snapshot();},
                    Some(command)=>{
                        // Nonfatal route notices are not failures of a pending form.
                        // Keep the actual failed request in snapshots, with strict bounds.
                        let room_request=match &command {
                            Command::CreateCommunity{request_id,..}|Command::Join{request_id,..}
                                if validate_room_request_id(request_id).is_ok()=>Some(request_id.clone()),
                            _=>None,
                        };
                        match self.command(command) {
                            Ok(false)=>break,
                            Err(e)=>{
                                let message=format!("{e:#}");
                                if let Some(request_id)=room_request {
                                    self.last_room_open_failed=Some(RoomOpenFailure{request_id,message:message.chars().take(512).collect()});
                                    self.snapshot();
                                }
                                self.notice(message);
                            },
                            _=>{},
                        }
                    },None=>break },
                event=self.auto.events.recv(),if self.auto_events_open=>{
                    match event {
                        Some(AutoEvent::Ready(_))=>{self.refresh_auto_hint();self.snapshot();},
                        Some(AutoEvent::RouteUpdate {peer,connection,route})=>{if let Ok(peer)=peer.parse::<PeerId>() {
                            if route==AutoRoute::Closed {self.auto_routes.remove(&(peer,connection));}
                            else if self.auto_routes.len()<128 || self.auto_routes.contains_key(&(peer,connection)) {self.auto_routes.insert((peer,connection),route);}
                        }},
                        Some(AutoEvent::Failure {peer,message})=>{if peer.is_none() {self.auto_status=message;}},
                        None=>{self.auto_events_open=false;self.auto_status="Автоподключение остановлено. Выключите и включите его снова".into();},
                    }
                },
                _=tick.tick()=>self.voice_tick(),
                _=tunnel_tick.tick()=>self.tunnel_tick(),
                _=sync.tick()=>{self.reserve_relays();self.sync_all(); self.announce(); },
                _=snapshot.tick()=>{self.refresh_auto_hint();self.snapshot();},
                _=media_tick.tick()=>{
                    self.calls.prune();
                    self.media_rates.retain(|_,(time,_)|time.elapsed()<Duration::from_secs(30));
                    if self.calls.active.is_some() && (!self.bridge.lease_alive()
                        || (!self.bridge.native_call_alive() && self.calls.expired())) {self.leave_call();}
                    self.announce_call();self.publish_media();
                },
                event=self.swarm.select_next_some()=>match event {
                    SwarmEvent::NewListenAddr { address,.. }=>{
                        self.refresh_local_interfaces();
                        let address=network::owned_address(address,self.identity.public().to_peer_id()).to_string();
                        if crypto::validate_address(&address).is_ok() { self.addresses.insert(address); } self.snapshot();
                    },
                    SwarmEvent::ExpiredListenAddr {address,..}=>{
                        self.addresses.remove(&network::owned_address(address,self.identity.public().to_peer_id()).to_string());
                        self.refresh_local_interfaces();
                    },
                    SwarmEvent::ListenerClosed {listener_id,addresses,..}=>{
                        self.relay_listeners.retain(|_,id|*id!=listener_id);
                        for address in addresses {self.addresses.remove(&network::owned_address(address,self.identity.public().to_peer_id()).to_string());}
                        self.refresh_local_interfaces();
                        self.snapshot();self.announce_call();
                    },
                    SwarmEvent::ConnectionEstablished { peer_id,connection_id,endpoint,.. }=>{
                        let automatic=self.is_automatic_route(peer_id,&endpoint);
                        self.routes.insert(connection_id,ConnectionRoute {peer:peer_id.to_string(),address:if automatic {format!("iroh:{} / connecting",self.contact_endpoint(peer_id))} else {format!("{endpoint:?}")},relayed:endpoint.is_relayed(),transport:if automatic {"automatic"} else {"native"}.into(),path:if automatic {"connecting"} else if endpoint.is_relayed() {"relay"} else {"direct"}.into()});
                        self.swarm.behaviour_mut().gossip.add_explicit_peer(&peer_id);
                        self.status=if automatic {"Защищённое соединение установлено автоматически"} else if endpoint.is_relayed() {"Защищённое соединение через узел участника"} else {"Прямое защищённое соединение установлено"}.into();
                        for room in self.rooms.keys().cloned().collect::<Vec<_>>() { self.request_sync(peer_id,room); }
                        self.announce();self.snapshot();
                        self.announce_call();
                    },
                    SwarmEvent::ConnectionClosed { peer_id,connection_id,num_established,.. }=>{
                        self.routes.remove(&connection_id);
                        if num_established!=0 {continue;}
                        self.swarm.behaviour_mut().gossip.remove_explicit_peer(&peer_id);
                        self.presence.retain(|(p,_),_| p!=&peer_id);self.voice_sequence.retain(|(p,_),_| p!=&peer_id);self.rates.remove(&peer_id);
                        self.cursors.retain(|(p,_),_| p!=&peer_id);
                        self.room_synced.retain(|(p,_),_|p!=&peer_id);
                        self.auto_routes.retain(|(p,_),_|p!=&peer_id);
                        self.pending.retain(|_,p|p.peer!=peer_id);
                        // Call membership follows authenticated overlay presence,
                        // not an individual TCP connection. Direct SRTP may still
                        // be healthy while signalling takes another mesh route.
                        self.status="Участник отключился; история сохранена локально".into();self.snapshot();
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Mdns(mdns::Event::Discovered(peers)))=>{
                        for (peer,address) in peers.into_iter().take(32) {
                            let value=address.with(libp2p::multiaddr::Protocol::P2p(peer)).to_string();
                            if self.known_addresses.len()<256 && crypto::validate_address(&value).is_ok() { self.known_addresses.insert(value.clone()); }
                            if !self.swarm.is_connected(&peer) { let _=self.dial(&value); }
                        }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Identify(libp2p::identify::Event::Received {peer_id,info,..}))=>{
                        let automatic=self.auto_proxies.contains_key(&peer_id) || self.rooms.values().any(|r|r.internet.iter().any(|h|h.peer==peer_id.to_string()));
                        if !self.options.relay_only && !automatic {
                            for address in info.listen_addrs.into_iter().take(16) {
                                let value=address.with(libp2p::multiaddr::Protocol::P2p(peer_id));
                                if crypto::validate_address(&value.to_string()).is_ok() {self.swarm.add_peer_address(peer_id,value);}
                            }
                            let trusted=self.options.relays.iter().filter_map(|r|network::relay_base(r).ok()).any(|a|matches!(a.iter().last(),Some(libp2p::multiaddr::Protocol::P2p(p)) if p==peer_id));
                            if trusted {self.swarm.add_external_address(info.observed_addr);}
                        }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Dcutr(event))=>{if event.result.is_ok() {self.status="NAT пройден: установлено прямое соединение".into();}},
                    SwarmEvent::Behaviour(BehaviourEvent::Gossip(gossipsub::Event::Message { message,.. }))=>{
                        if let Some(room)=self.rooms.keys().find(|r|network::media_topic(r).hash()==message.topic).cloned() {
                            // Strict signed GossipSub binds message.source to the
                            // original publisher, not the forwarding neighbour.
                            if let Some(source)=message.source {if message.data.len()<=192*1024 {
                                if let Ok(payload)=serde_json::from_slice::<network::MediaGossip>(&message.data) {
                                    if payload.room==room {if let Ok(sealed)=STANDARD.decode(payload.sealed) {let _=self.media_request(source,WireRequest {room,sealed});}}
                                }
                            }}
                            continue;
                        }
                        let room=self.rooms.keys().find(|r| network::topic(r).hash()==message.topic).cloned();
                        if let Some(room)=room { if let Err(e)=self.receive_event(&room,&message.data,true) { self.status=format!("Пакет отклонён: {e}"); } }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Exchange(request_response::Event::Message { peer,message,.. }))=>match message {
                        request_response::Message::Request { request,channel,.. }=>{
                            let known=self.rooms.contains_key(&request.room);
                            let response=match self.request(peer,request) { Ok(response)=>response,Err(error)=>{
                                if known { self.status=format!("Запрос отклонён: {error}"); }
                                WireResponse { sealed:vec![] }
                            } };
                            let _=self.swarm.behaviour_mut().exchange.send_response(channel,response);
                        },
                        request_response::Message::Response { request_id,response }=>{ if let Err(e)=self.response(peer,request_id,response) { self.status=format!("История отклонена: {e}"); } },
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Exchange(request_response::Event::OutboundFailure { request_id,error,.. }))=>{
                        if let Some(pending)=self.pending.remove(&request_id) { self.trace(format!("sync failure {request_id:?} peer={} age_ms={} error={error}",pending.peer,pending.started.elapsed().as_millis())); }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Media(request_response::Event::Message {peer,message,..}))=>{
                        if let request_response::Message::Request {request,channel,..}=message {
                            let _=self.media_request(peer,request);
                            let _=self.swarm.behaviour_mut().media.send_response(channel,WireResponse {sealed:vec![]});
                        }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Tunnel(request_response::Event::Message {peer,message,..}))=>{
                        match message {
                            request_response::Message::Request {request,channel,..}=>{
                                let accepted=self.tunnel_request(peer,request).is_ok();
                                let _=self.swarm.behaviour_mut().tunnel.send_response(channel,network::TunnelResponse {accepted});
                            },
                            request_response::Message::Response {request_id,..}=>{self.tunnel_pending.remove(&request_id);},
                        }
                    },
                    SwarmEvent::Behaviour(BehaviourEvent::Tunnel(request_response::Event::OutboundFailure {request_id,..}))=>{self.tunnel_pending.remove(&request_id);},
                    SwarmEvent::OutgoingConnectionError { error,.. }=>{
                        self.trace(format!("connection attempt failed: {error}"));
                        self.status=if self.routes.is_empty() {"Подключение пока недоступно. Проверьте приглашение и узлы участников"} else {"Связь работает; недоступный запасной маршрут будет проверен снова"}.into();
                    },
                    _=>{},
                },
            }
        }
        self.auto.shutdown().await;
        Ok(())
    }
}

const MAX_LIVE_MESSAGE_IDS: usize = 512;

fn current_listener_ips<'a>(addresses:impl IntoIterator<Item=&'a libp2p::Multiaddr>)->BTreeSet<std::net::IpAddr> {
    use libp2p::multiaddr::Protocol;
    let mut ips:BTreeSet<_>=addresses.into_iter().filter(|a|!a.iter().any(|p|matches!(p,Protocol::P2pCircuit)))
        .filter_map(|a|a.iter().find_map(|p|match p {Protocol::Ip4(ip)=>Some(std::net::IpAddr::V4(ip)),Protocol::Ip6(ip)=>Some(std::net::IpAddr::V6(ip)),_=>None}))
        .filter(|ip|!ip.is_unspecified()&&!ip.is_multicast()).collect();
    while ips.len()>63 {ips.pop_last();}
    ips
}

fn remember_live_message(ids: &mut VecDeque<String>, id: String) {
    // Called only for a newly inserted signed gossip Message (files included).
    // This bounded process-session hint is not a persistent unread counter.
    if ids.len() == MAX_LIVE_MESSAGE_IDS { ids.pop_front(); }
    ids.push_back(id);
}

fn validate_room_request_id(request_id: &str) -> Result<()> {
    ensure!(!request_id.trim().is_empty() && request_id.len() <= 64 && !request_id.chars().any(char::is_control), "Неверный ID запроса открытия сообщества");
    Ok(())
}

fn headless_theme(v: &serde_json::Value) -> Result<Command> {
    let name = v.get("theme").and_then(serde_json::Value::as_str).context("Нет строки theme")?;
    Ok(Command::SetTheme { theme: serde_json::from_value(serde_json::Value::String(name.to_owned()))
        .context("Тема должна быть signal или daylight")? })
}

fn next_address_index(attempts:&mut HashMap<PeerId,usize>,peer:PeerId,count:usize)->usize {
    let counter=attempts.entry(peer).or_default();
    let index=*counter%count;*counter=counter.wrapping_add(1);index
}

fn auto_route_state<'a>(routes:impl Iterator<Item=&'a AutoRoute>)->(&'static str,bool) {
    let (mut direct,mut relay,mut unknown)=(false,false,false);
    for route in routes {match route {AutoRoute::Direct {..}=>direct=true,AutoRoute::Relayed {..}=>relay=true,AutoRoute::Unknown=>unknown=true,AutoRoute::Closed=>{}}}
    match (direct,relay,unknown) {(true,false,false)=>("direct",false),(false,true,false)=>("relay",true),(false,false,_)=>("connecting",false),_=>("mixed",relay)}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_ui_inputs_are_strict_and_activity_hints_are_bounded() {
        assert!(matches!(headless_theme(&serde_json::json!({"theme":"daylight"})).unwrap(), Command::SetTheme {theme:Appearance::Daylight}));
        assert!(matches!(headless_theme(&serde_json::json!({"theme":"signal"})).unwrap(), Command::SetTheme {theme:Appearance::Signal}));
        for value in [serde_json::json!({}), serde_json::json!({"theme":"unknown"}), serde_json::json!({"theme":true}), serde_json::json!({"theme":{"daylight":null}})] {
            assert!(headless_theme(&value).is_err());
        }
        assert!(validate_room_request_id(&uuid::Uuid::new_v4().to_string()).is_ok());
        for value in [String::new(), " ".into(), "x".repeat(65), "bad\nrequest".into()] {
            assert!(validate_room_request_id(&value).is_err());
        }
        let mut ids = VecDeque::new();
        for i in 0..MAX_LIVE_MESSAGE_IDS + 20 { remember_live_message(&mut ids, format!("id{i}")); }
        assert_eq!(ids.len(), MAX_LIVE_MESSAGE_IDS);
        assert_eq!(ids.front().map(String::as_str), Some("id20"));
    }
    #[test]
    fn unknown_and_mixed_automatic_paths_are_not_reported_as_direct() {
        assert_eq!(auto_route_state([].iter()),("connecting",false));
        assert_eq!(auto_route_state([AutoRoute::Unknown].iter()),("connecting",false));
        assert_eq!(auto_route_state([AutoRoute::Direct {address:"127.0.0.1:1".into()},AutoRoute::Relayed {relay:"https://relay.example".into()}].iter()),("mixed",true));
        assert_eq!(auto_route_state([AutoRoute::Relayed {relay:"https://relay.example".into()}].iter()),("relay",true));
    }
    #[test]
    fn listener_expiry_removes_only_departed_interfaces_and_never_admits_relay_ips() {
        let peer=identity::Keypair::generate_ed25519().public().to_peer_id();
        let tcp:libp2p::Multiaddr="/ip4/192.0.2.1/tcp/41000".parse().unwrap();
        let quic:libp2p::Multiaddr="/ip4/192.0.2.1/udp/41000/quic-v1".parse().unwrap();
        let other:libp2p::Multiaddr="/ip4/198.51.100.1/tcp/42000".parse().unwrap();
        let relay:libp2p::Multiaddr=format!("/ip4/203.0.113.1/tcp/43000/p2p/{peer}/p2p-circuit").parse().unwrap();
        let a:std::net::IpAddr="192.0.2.1".parse().unwrap();
        let b:std::net::IpAddr="198.51.100.1".parse().unwrap();
        let mut listeners=vec![tcp.clone(),quic.clone(),other.clone(),relay];
        assert_eq!(current_listener_ips(&listeners),BTreeSet::from([a,b]));
        listeners.retain(|v|v!=&tcp);assert!(current_listener_ips(&listeners).contains(&a));
        listeners.retain(|v|v!=&quic);assert_eq!(current_listener_ips(&listeners),BTreeSet::from([b]));
        listeners.retain(|v|v!=&other);assert!(current_listener_ips(&listeners).is_empty());
    }

    #[test]
    fn reconnect_batches_do_not_starve_alternative_peer_addresses() {
        let peers:Vec<_>=(0..64).map(|_|identity::Keypair::generate_ed25519().public().to_peer_id()).collect();
        let mut counters=HashMap::new();let mut visited:HashMap<PeerId,BTreeSet<usize>>=HashMap::new();
        for round in 0..4 { for offset in 0..32 {
            let peer=peers[(round*32+offset)%peers.len()];
            visited.entry(peer).or_default().insert(next_address_index(&mut counters,peer,2));
        } }
        assert!(peers.iter().all(|p|visited[p].len()==2));assert_eq!(counters.len(),64);
    }
}

/// Line-delimited JSON control for deterministic local, multi-process smoke tests.
/// This API has no socket or network listener; it reads only the process stdin.
pub fn headless(mut handle: EngineHandle, script: bool) -> Result<()> {
    let commands=handle.commands.clone();
    if script {
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                let result=(||->Result<Command> {
                    let v:serde_json::Value=serde_json::from_str(&line)?;
                    let field=|key:&str|->Result<String>{ Ok(v.get(key).and_then(|v|v.as_str()).with_context(||format!("Нет {key}"))?.into()) };
                    Ok(match field("op")?.as_str() {
                        "create"=>Command::CreateCommunity { name:field("name")?,request_id:uuid::Uuid::new_v4().to_string() },
                        "join"=>Command::Join { invite:field("invite")?,request_id:uuid::Uuid::new_v4().to_string() },
                        "theme"=>headless_theme(&v)?,
                        "send"=>Command::SendMessage { room_id:field("room")?,channel_id:field("channel")?,text:field("text")? },
                        "nickname"=>Command::SetNickname { nickname:field("name")? },
                        "dial"=>Command::Dial { address:field("address")? },
                        "network"=>Command::ConfigureNetwork {relays:serde_json::from_value(v.get("relays").cloned().context("Нет relays")?)?},
                        "import_network"=>Command::ImportNetwork {profile:field("profile")?},
                        "retry"=>Command::RetryConnection {room_id:field("room")?},
                        "auto_network"=>Command::SetAutoNetwork {enabled:v.get("enabled").and_then(serde_json::Value::as_bool).context("Нет enabled")?},
                        "edit"=>Command::EditMessage { room_id:field("room")?,message_id:field("message")?,text:field("text")? },
                        "delete"=>Command::DeleteMessage { room_id:field("room")?,message_id:field("message")? },
                        "file"=>Command::SendFile { room_id:field("room")?,channel_id:field("channel")?,path:PathBuf::from(field("path")?) },
                        "save"=>Command::SaveFile { room_id:field("room")?,message_id:field("message")?,path:PathBuf::from(field("path")?) },
                        "refresh"=>Command::Refresh,"quit"=>Command::Shutdown,_=>bail!("Неизвестная команда"),
                    })
                })();
                match result { Ok(command)=>{ if commands.blocking_send(command).is_err(){break;} },Err(e)=>eprintln!("{e:#}") }
            }
            let _=commands.blocking_send(Command::Shutdown);
        });
    }
    for event in &handle.events {
        match event {
            UiEvent::Snapshot(s)=>{
                let rooms:Vec<_>=s.rooms.iter().map(|r|serde_json::json!({"id":r.id,"name":r.name,"invite":r.invite,"connection":r.connection,"channels":r.channels,"messages":r.messages.iter().map(|(channel,messages)|serde_json::json!({"channel":channel,"items":messages.iter().map(|m|serde_json::json!({"id":m.id,"author":m.author,"text":m.text,"attachment":m.attachment.as_ref().map(|a|&a.name)})).collect::<Vec<_>>()})).collect::<Vec<_>>()})).collect();
                println!("{}",serde_json::json!({"event":"state","theme":s.theme,"room_opened":s.room_opened,"room_open_failed":s.room_open_failed,"peer":s.local_peer,"addresses":s.addresses,"peers":s.connected_peers,"rooms":rooms,"status":s.status,"media_url":s.media_url,"network":s.network}));
            },
            UiEvent::Notice(message)=>println!("{}",serde_json::json!({"event":"notice","message":message})),
            UiEvent::Saved(path)=>println!("{}",serde_json::json!({"event":"saved","path":path})),
            UiEvent::OpenCall {owner,..}=>{owner.revoke();println!("{}",serde_json::json!({"event":"notice","message":"Звонок открывается в графическом интерфейсе Volna"}));},
        }
        let _=std::io::stdout().flush();
    }
    handle.shutdown(); Ok(())
}
