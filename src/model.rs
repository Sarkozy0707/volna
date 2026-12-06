use crate::{contracts::*, crypto::{self, RoomSecret}};
use anyhow::{Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use libp2p::identity;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const MAX_FILE_BYTES: usize = 256 * 1024;
pub const MAX_TEXT_CHARS: usize = 4000;
pub const MAX_ROOM_EVENTS: usize = 20_000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Attachment { pub name: String, pub hash: String, pub data: String }

impl Attachment {
    pub fn from_bytes(name: String, bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.len() <= MAX_FILE_BYTES, "Файл должен быть не больше 256 КиБ");
        ensure!(safe_name(&name), "Неверное имя файла");
        Ok(Self { name, hash: crypto::hash(bytes), data: STANDARD.encode(bytes) })
    }
    pub fn bytes(&self) -> Result<Vec<u8>> {
        ensure!(safe_name(&self.name) && self.data.len() <= MAX_FILE_BYTES * 4 / 3 + 4, "Неверное вложение");
        let bytes = STANDARD.decode(&self.data)?;
        ensure!(bytes.len() <= MAX_FILE_BYTES && crypto::hash(&bytes) == self.hash, "Повреждённое вложение");
        Ok(bytes)
    }
}
fn safe_name(s: &str) -> bool { !s.is_empty() && s.len() <= 240 && !s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':')) && s != "." && s != ".." }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum EventKind {
    Join,
    ChannelCreate { id: String, name: String, kind: ChannelKind },
    Message { channel_id: String, text: String, attachment: Option<Attachment> },
    Edit { message_id: String, text: String },
    Delete { message_id: String },
    Reaction { message_id: String, emoji: String },
    RoleSet { peer_id: String, role: Role },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EventBody {
    pub version: u8, pub id: String, pub room_id: String, pub author: String,
    pub nickname: String, pub lamport: u64, pub timestamp_ms: u64, pub kind: EventKind,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SignedEvent { pub body: EventBody, pub public_key: Vec<u8>, pub signature: Vec<u8> }

impl SignedEvent {
    pub fn create(room_id: String, nickname: String, lamport: u64, kind: EventKind, key: &identity::Keypair) -> Result<Self> {
        let mut body = EventBody { version: 1, id: String::new(), room_id, author: key.public().to_peer_id().to_string(), nickname, lamport, timestamp_ms: now_ms(), kind };
        body.id = crypto::hash(&serde_json::to_vec(&body)?);
        let mut bytes = crypto::PROTOCOL.to_vec(); bytes.extend(serde_json::to_vec(&body)?);
        Ok(Self { body, public_key: key.public().encode_protobuf(), signature: key.sign(&bytes)? })
    }
    pub fn verify(&self, room: &RoomSecret) -> Result<()> {
        let b = &self.body;
        ensure!(b.version == 1 && b.room_id == room.id(), "Неверная версия или сообщество");
        let mut binding = b.clone(); binding.id.clear();
        ensure!(b.id == crypto::hash(&serde_json::to_vec(&binding)?), "ID события не соответствует содержимому");
        ensure!(b.lamport > 0 && b.lamport < i64::MAX as u64, "Неверный счётчик");
        ensure!(!b.nickname.trim().is_empty() && b.nickname.chars().count() <= 40 && !b.nickname.chars().any(char::is_control), "Неверный псевдоним");
        let mut bytes = crypto::PROTOCOL.to_vec(); bytes.extend(serde_json::to_vec(b)?);
        crypto::verify_author(&self.public_key, &b.author, &bytes, &self.signature)?;
        match &b.kind {
            EventKind::ChannelCreate { id, name, .. } => { uuid::Uuid::parse_str(id)?; ensure!(!name.trim().is_empty() && name.chars().count() <= 40 && !name.chars().any(char::is_control), "Неверное имя канала"); },
            EventKind::Message { text, attachment, .. } => {
                ensure!(text.chars().count() <= MAX_TEXT_CHARS && (!text.trim().is_empty() || attachment.is_some()), "Пустое или слишком длинное сообщение");
                if let Some(a) = attachment { a.bytes()?; }
            },
            EventKind::Edit { text, .. } => ensure!(!text.trim().is_empty() && text.chars().count() <= MAX_TEXT_CHARS, "Неверный текст"),
            EventKind::Reaction { emoji, .. } => ensure!(["+1", "heart", "smile", "👍", "❤", "❤️", "🔥", "😂", "🎉"].contains(&emoji.as_str()), "Неизвестная реакция"),
            EventKind::RoleSet { peer_id, role } => { let _: libp2p::PeerId = peer_id.parse()?; ensure!(*role != Role::Owner, "Владелец неизменяем"); },
            _ => {},
        }
        Ok(())
    }
    pub fn encrypt(&self, room: &RoomSecret) -> Result<Vec<u8>> { crypto::seal(&room.key, room.id().as_bytes(), &serde_json::to_vec(self)?) }
    pub fn decrypt(room: &RoomSecret, wire: &[u8]) -> Result<Self> {
        let event: Self = serde_json::from_slice(&crypto::open(&room.key, room.id().as_bytes(), wire)?)?;
        event.verify(room)?; Ok(event)
    }
}

pub fn now_ms() -> u64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as u64 }

pub struct RoomState {
    pub channels: Vec<ChannelView>, pub members: BTreeMap<String, MemberView>,
    pub messages: BTreeMap<String, Vec<MessageView>>, pub applied: BTreeSet<String>,
}

impl RoomState {
    pub fn build(secret: &RoomSecret, events: &[SignedEvent]) -> Self {
        let owner = &secret.descriptor.body.owner;
        let mut state = Self { channels: vec![], members: BTreeMap::new(), messages: BTreeMap::new(), applied: BTreeSet::new() };
        state.members.insert(owner.clone(), MemberView { peer_id: owner.clone(), name: "Владелец".into(), role: Role::Owner });
        let mut sorted: Vec<_> = events.iter().collect();
        // lamport is an author-local sequence in protocol v1. Never adopt a peer's
        // counter. Dependency phases make history independent of delivery order.
        fn phase(kind: &EventKind) -> u8 { match kind { EventKind::Join=>0, EventKind::ChannelCreate {..}|EventKind::RoleSet {..}=>1, EventKind::Message {..}=>2, EventKind::Edit {..}|EventKind::Reaction {..}=>3, EventKind::Delete {..}=>4 } }
        sorted.sort_by(|a,b| (phase(&a.body.kind), &a.body.lamport, &a.body.author, &a.body.id).cmp(&(phase(&b.body.kind), &b.body.lamport, &b.body.author, &b.body.id)));
        let mut reactions: BTreeSet<(String, String, String)> = BTreeSet::new();
        for event in sorted {
            let b = &event.body;
            if state.applied.contains(&b.id) { continue; }
            // Moderator is a visible membership role in v1. Administrative authority is owner-only.
            let is_owner = &b.author == owner;
            let permitted = match &b.kind {
                EventKind::Join => {
                    state.members.entry(b.author.clone()).and_modify(|m| m.name = b.nickname.clone())
                        .or_insert(MemberView { peer_id: b.author.clone(), name: b.nickname.clone(), role: if is_owner { Role::Owner } else { Role::Member } }); true
                },
                EventKind::ChannelCreate { id, name, kind } => {
                    if !is_owner || state.channels.len() >= 64 || state.channels.iter().any(|c| c.id == *id) { false }
                    else { state.channels.push(ChannelView { id: id.clone(), name: name.clone(), kind: *kind }); true }
                },
                EventKind::RoleSet { peer_id, role } => {
                    if !is_owner || peer_id == owner { false } else if let Some(member) = state.members.get_mut(peer_id) { member.role = *role; true } else { false }
                },
                EventKind::Message { channel_id, text, attachment } => {
                    if !state.channels.iter().any(|c| c.id == *channel_id && c.kind == ChannelKind::Text) { false }
                    else {
                        state.members.entry(b.author.clone()).or_insert(MemberView { peer_id: b.author.clone(), name: b.nickname.clone(), role: if is_owner { Role::Owner } else { Role::Member } });
                        state.messages.entry(channel_id.clone()).or_default().push(MessageView {
                            id: b.id.clone(), author: b.author.clone(), author_name: b.nickname.clone(), text: text.clone(), timestamp_ms: b.timestamp_ms, edited: false,
                            attachment: attachment.as_ref().map(|a| AttachmentView { name: a.name.clone(), size: a.data.len() * 3 / 4 - a.data.bytes().rev().take_while(|&b| b==b'=').count(), hash: a.hash.clone(), available: true }), reactions: BTreeMap::new(),
                        }); true
                    }
                },
                EventKind::Edit { message_id, text } => {
                    if let Some(m) = state.messages.values_mut().flatten().find(|m| m.id == *message_id && m.author == b.author) { m.text = text.clone(); m.edited = true; true } else { false }
                },
                EventKind::Delete { message_id } => {
                    let mut removed = false;
                    for messages in state.messages.values_mut() { messages.retain(|m| { let keep = m.id != *message_id || !(m.author == b.author || is_owner); removed |= !keep; keep }); } removed
                },
                EventKind::Reaction { message_id, emoji } => {
                    let key = (message_id.clone(), emoji.clone(), b.author.clone());
                    if let Some(m) = state.messages.values_mut().flatten().find(|m| m.id == *message_id) {
                        if reactions.remove(&key) { if let Some(count) = m.reactions.get_mut(emoji) { *count = count.saturating_sub(1); } }
                        else { reactions.insert(key); *m.reactions.entry(emoji.clone()).or_default() += 1; } true
                    } else { false }
                },
            };
            if permitted { state.applied.insert(b.id.clone()); }
        }
        for messages in state.messages.values_mut() { messages.sort_by(|a,b| (&a.timestamp_ms,&a.author,&a.id).cmp(&(&b.timestamp_ms,&b.author,&b.id))); }
        state
    }
}

pub fn local_sequence<'a>(local_peer: &str, events: impl Iterator<Item=&'a SignedEvent>) -> u64 {
    events.filter(|e| e.body.author==local_peer).map(|e|e.body.lamport).max().unwrap_or(0)
}
