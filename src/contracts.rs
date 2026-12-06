use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Appearance { #[default] Signal, Daylight }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomOpenResult { pub request_id: String, pub room_id: String }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RoomOpenFailure { pub request_id: String, pub message: String }

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum ChannelKind { Text, Voice }

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Role { Owner, Moderator, Member }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChannelView { pub id: String, pub name: String, pub kind: ChannelKind }

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemberView { pub peer_id: String, pub name: String, pub role: Role }

#[derive(Clone, Debug)]
pub struct AttachmentView { pub name: String, pub size: usize, pub hash: String, pub available: bool }

#[derive(Clone, Debug)]
pub struct MessageView {
    pub id: String, pub author: String, pub author_name: String, pub text: String,
    pub timestamp_ms: u64, pub edited: bool, pub attachment: Option<AttachmentView>,
    pub reactions: BTreeMap<String, usize>,
}

#[derive(Clone, Debug)]
pub struct RoomView {
    pub id: String, pub name: String, pub owner: String, pub channels: Vec<ChannelView>,
    pub members: Vec<MemberView>, pub messages: BTreeMap<String, Vec<MessageView>>,
    pub invite: String,
    pub connection:ConnectionView,
}

#[derive(Clone,Debug,Default,Serialize,Deserialize)]
pub struct ConnectionView {pub phase:String,pub detail:String,pub can_call:bool,pub can_retry:bool}

#[derive(Clone, Debug, Default)]
pub struct ViewState {
    pub theme: Appearance,
    /// Last successful local Create/Join, repeated until another one succeeds.
    pub room_opened: Option<RoomOpenResult>,
    /// Last failed local Create/Join, repeated so a dropped UI event cannot hide it.
    pub room_open_failed: Option<RoomOpenFailure>,
    /// At most 512 newly stored gossip message IDs in this process session.
    /// History sync is excluded; this is not a lifetime delivery/read receipt.
    pub live_message_ids: Vec<String>,
    pub local_peer: String, pub nickname: String, pub rooms: Vec<RoomView>,
    pub connected_peers: Vec<String>, pub addresses: Vec<String>, pub status: String,
    pub voice: Option<(String, String)>, pub muted: bool, pub deafened: bool,
    pub media_url:String,
    pub call_participants:Vec<serde_json::Value>,
    pub network:NetworkView,
}

#[derive(Clone,Debug,Default,Serialize,Deserialize)]
pub struct ConnectionRoute {pub peer:String,pub address:String,pub relayed:bool,#[serde(default)] pub transport:String,#[serde(default)] pub path:String}
#[derive(Clone,Debug,Default,Serialize,Deserialize)]
pub struct NetworkView {
    pub relays:Vec<String>,pub reserved_relays:usize,pub direct_connections:usize,pub relayed_connections:usize,
    pub status:String,pub connection_routes:Vec<ConnectionRoute>,
    pub tunnel_sent:u64,pub tunnel_received:u64,pub tunnel_sent_bytes:u64,pub tunnel_received_bytes:u64,
    pub auto_enabled:bool,pub auto_ready:bool,pub auto_status:String,pub auto_endpoint:String,pub auto_mode:String,pub mixed_connections:usize,
}

#[derive(Debug)]
pub enum Command {
    CreateCommunity { name: String, request_id: String },
    Join { invite: String, request_id: String },
    SetTheme { theme: Appearance },
    SetNickname { nickname: String },
    CreateChannel { room_id: String, name: String, kind: ChannelKind },
    SendMessage { room_id: String, channel_id: String, text: String },
    EditMessage { room_id: String, message_id: String, text: String },
    DeleteMessage { room_id: String, message_id: String },
    React { room_id: String, message_id: String, emoji: String },
    SetRole { room_id: String, peer_id: String, role: Role },
    SendFile { room_id: String, channel_id: String, path: PathBuf },
    SaveFile { room_id: String, message_id: String, path: PathBuf },
    JoinVoice { room_id: String, channel_id: String },
    LeaveVoice,
    SetMute(bool),
    SetDeafen(bool),
    OpenCall { request_id:uuid::Uuid,room_id:String,channel_id:String },
    Media { authority:crate::media_bridge::MediaAuthority,command:crate::calls::MediaCommand,reply:tokio::sync::oneshot::Sender<Result<serde_json::Value,String>> },
    Dial { address: String },
    ConfigureNetwork {relays:Vec<String>},
    ImportNetwork {profile:String},
    RetryConnection {room_id:String},
    SetAutoNetwork {enabled:bool},
    Refresh,
    Shutdown,
}

#[derive(Clone, Debug)]
pub enum UiEvent {
    Snapshot(ViewState), Notice(String), Saved(PathBuf),
    OpenCall { request_id:uuid::Uuid,room_id: String, channel_id: String, url: String, owner: crate::media_bridge::NativeHostLease },
}

pub struct EngineHandle {
    pub commands: tokio::sync::mpsc::Sender<Command>,
    pub events: std::sync::mpsc::Receiver<UiEvent>,
    pub(crate) worker: Option<std::thread::JoinHandle<()>>,
}

impl EngineHandle {
    pub fn shutdown(&mut self) {
        if self.worker.is_some() {
            let _ = self.commands.blocking_send(Command::Shutdown);
            if let Some(worker) = self.worker.take() { let _ = worker.join(); }
        }
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;

    #[test]
    fn appearance_is_lowercase_and_unknown_values_are_rejected() {
        assert_eq!(ViewState::default().theme, Appearance::Signal);
        for (theme, name) in [(Appearance::Signal, "signal"), (Appearance::Daylight, "daylight")] {
            let encoded = serde_json::to_value(theme).unwrap();
            assert_eq!(encoded, serde_json::json!(name));
            assert_eq!(serde_json::from_value::<Appearance>(encoded).unwrap(), theme);
        }
        for value in [serde_json::json!("unknown"), serde_json::json!("Signal"), serde_json::Value::Null, serde_json::json!(true)] {
            assert!(serde_json::from_value::<Appearance>(value).is_err());
        }
    }
}
