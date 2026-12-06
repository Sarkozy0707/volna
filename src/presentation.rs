//! Local presentation state; no remote read receipts or timestamps are inferred.
//!
//! Badges are bounded process-session activity, not exact lifetime unread.
//! Only IDs explicitly marked by Engine as newly stored gossip Message/File
//! can become unread; later history backfill never becomes new activity merely
//! because an ID was absent from an older snapshot. A burst beyond the 512-ID
//! engine hint window can be missed. First snapshots and initial sync are baselines.
//!
//! Call observe(new_snapshot), repair navigation, then select(room, channel).
//! Selecting/observing the selected channel clears only that channel's badge.
//! Existing UI draft storage remains responsible for compose text.

use std::collections::{BTreeMap, BTreeSet};

use crate::contracts::{ChannelKind, MessageView, ViewState};

pub const MAX_TRACKED_ROOMS: usize = 32;
pub const MAX_CHANNELS_PER_ROOM: usize = 64;
pub const MAX_SEEN_PER_CHANNEL: usize = 500;
const MAX_ID_BYTES: usize = 128;
const MAX_LIVE_IDS: usize = 512;

#[derive(Default)]
struct ChannelState {
    initialized: bool,
    // One retained ID per message, with its local unread flag. Deleted or
    // cropped messages leave this map; no second unbounded lifetime-ID set.
    seen: BTreeMap<String, bool>,
}

#[derive(Default)]
pub struct UnreadTracker {
    channels: BTreeMap<(String, String), ChannelState>,
    priming_rooms: BTreeMap<String, bool>,
    selected: Option<(String, String)>,
    local_peer: Option<String>,
}

impl UnreadTracker {
    pub fn observe(&mut self, view: &ViewState) {
        if view.local_peer.len() > MAX_ID_BYTES { return; }
        if self.local_peer.as_deref() != Some(view.local_peer.as_str()) {
            // Profile identities have separate local presentation state.
            self.channels.clear();
            self.priming_rooms.clear();
            self.selected = None;
            self.local_peer = Some(view.local_peer.clone());
        }

        let live_ids: BTreeSet<_> = view.live_message_ids.iter().take(MAX_LIVE_IDS)
            .filter(|id| valid_id(id)).map(String::as_str).collect();
        let mut active = BTreeSet::new();
        let mut rooms = BTreeSet::new();
        for room in view.rooms.iter().take(MAX_TRACKED_ROOMS) {
            if !valid_id(&room.id) || !rooms.insert(room.id.clone()) { continue; }
            let priming = self.priming_rooms.entry(room.id.clone()).or_insert_with(|| {
                matches!(room.connection.phase.as_str(), "preparing" | "connecting" | "syncing" | "stale")
            });
            let baseline_room = *priming;
            if matches!(room.connection.phase.as_str(), "ready" | "waiting") { *priming = false; }

            for channel in room.channels.iter().take(MAX_CHANNELS_PER_ROOM) {
                if channel.kind != ChannelKind::Text || !valid_id(&channel.id) { continue; }
                let key = (room.id.clone(), channel.id.clone());
                if !active.insert(key.clone()) { continue; }
                let selected = self.selected.as_ref() == Some(&key);
                let state = self.channels.entry(key).or_default();
                let messages = room.messages.get(&channel.id).map(Vec::as_slice).unwrap_or_default();
                observe_channel(state, messages, &view.local_peer, selected, baseline_room, &live_ids);
            }
        }
        self.channels.retain(|key, _| active.contains(key));
        self.priming_rooms.retain(|room, _| rooms.contains(room));
        if self.selected.as_ref().is_some_and(|key| !active.contains(key)) { self.selected = None; }
    }

    /// Local navigation action; does not send anything to another participant.
    pub fn select(&mut self, room: &str, channel: &str) {
        if !valid_id(room) || !valid_id(channel) { return; }
        let key = (room.to_owned(), channel.to_owned());
        if let Some(state) = self.channels.get_mut(&key) {
            for unread in state.seen.values_mut() { *unread = false; }
        }
        self.selected = Some(key);
    }

    pub fn unread(&self, room: &str, channel: &str) -> usize {
        self.channels.iter().find(|((r, c), _)| r == room && c == channel)
            .map_or(0, |(_, state)| state.seen.values().filter(|unread| **unread).count())
    }

    pub fn room_unread(&self, room: &str) -> usize {
        self.channels.iter().filter(|((r, _), _)| r == room)
            .map(|(_, state)| state.seen.values().filter(|unread| **unread).count()).sum()
    }
}

fn valid_id(id: &str) -> bool { !id.is_empty() && id.len() <= MAX_ID_BYTES }

fn observe_channel(state: &mut ChannelState, messages: &[MessageView], local_peer: &str,
    selected: bool, baseline_room: bool, live_ids: &BTreeSet<&str>) {
    // Engine snapshots already contain the last 500 rows; enforce the bound
    // again without depending on sender-controlled timestamp/sequence values.
    let window: Vec<_> = messages.iter().rev().take(MAX_SEEN_PER_CHANNEL).rev()
        .filter(|message| valid_id(&message.id)).collect();
    let current_ids: BTreeSet<_> = window.iter().map(|message| message.id.as_str()).collect();
    let first_known = window.iter().position(|message| state.seen.contains_key(&message.id));
    let lost = state.seen.keys().any(|id| !current_ids.contains(id.as_str()));
    let may_backfill = state.seen.len() == MAX_SEEN_PER_CHANNEL && lost;
    let baseline = !state.initialized || baseline_room || selected;
    let mut previous = std::mem::take(&mut state.seen);

    for (index, message) in window.into_iter().enumerate() {
        let known = previous.remove_entry(message.id.as_str());
        let restored_prefix = may_backfill && first_known.is_none_or(|anchor| index < anchor);
        let unread = !baseline && message.author != local_peer
            && known.as_ref().map_or(live_ids.contains(message.id.as_str()) && !restored_prefix, |(_, unread)| *unread);
        let id = known.map(|(id, _)| id).unwrap_or_else(|| message.id.clone());
        state.seen.entry(id).or_insert(unread);
    }
    state.initialized = true;
    // A deletion from a full window can reveal previously cropped prefix rows.
    // Even if an old live hint remains, conservatively do not count them twice.
    // A complete full-window replacement without overlap is a fresh baseline.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{ChannelView, ConnectionView, MessageView, RoomView};

    fn message(id: impl Into<String>, author: &str) -> MessageView {
        MessageView { id: id.into(), author: author.into(), author_name: author.into(),
            text: "message".into(), timestamp_ms: 1, edited: false, attachment: None,
            reactions: BTreeMap::new() }
    }

    fn view(channels: Vec<(&str, Vec<MessageView>)>) -> ViewState {
        let room = RoomView { id: "room".into(), name: "Community".into(), owner: "me".into(),
            channels: channels.iter().map(|(id, _)| ChannelView {
                id: (*id).into(), name: (*id).into(), kind: ChannelKind::Text,
            }).collect(), members: vec![],
            messages: channels.into_iter().map(|(id, messages)| (id.into(), messages)).collect(),
            invite: String::new(), connection: ConnectionView::default() };
        ViewState { local_peer: "me".into(), rooms: vec![room], ..Default::default() }
    }

    fn incoming(state: &mut ViewState, channel: &str, id: &str, author: &str) {
        state.live_message_ids.push(id.into());
        state.rooms[0].messages.get_mut(channel).unwrap().push(message(id, author));
    }

    #[test]
    fn initial_history_is_a_baseline_and_own_messages_are_not_unread() {
        let mut tracker = UnreadTracker::default();
        let mut state = view(vec![("a", vec![message("history", "other")])]);
        tracker.observe(&state);
        assert_eq!(tracker.room_unread("room"), 0);
        incoming(&mut state, "a", "mine", "me");
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 0);
        // Even after the room is ready, a later history page is not live.
        state.rooms[0].connection.phase = "ready".into();
        state.rooms[0].messages.get_mut("a").unwrap().push(message("late-history", "other"));
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 0);
        incoming(&mut state, "a", "incoming", "other");
        tracker.observe(&state);
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 1);
    }

    #[test]
    fn edit_reaction_and_delete_rebuilds_do_not_create_incoming_ids() {
        let mut tracker = UnreadTracker::default();
        let mut state = view(vec![("a", vec![message("history", "other")])]);
        tracker.observe(&state);
        incoming(&mut state, "a", "incoming", "other");
        tracker.observe(&state);
        let rows = state.rooms[0].messages.get_mut("a").unwrap();
        rows[0].text = "edited".into();
        rows[0].edited = true;
        rows[0].reactions.insert("+1".into(), 2);
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 1);
        state.rooms[0].messages.get_mut("a").unwrap().remove(0);
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 1);
        state.rooms[0].messages.get_mut("a").unwrap().clear();
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 0);
    }

    #[test]
    fn selected_channel_is_read_without_clearing_another_channel() {
        let mut tracker = UnreadTracker::default();
        let mut state = view(vec![("a", vec![]), ("b", vec![])]);
        tracker.observe(&state);
        tracker.select("room", "a");
        incoming(&mut state, "a", "a1", "other");
        incoming(&mut state, "b", "b1", "other");
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 0);
        assert_eq!(tracker.unread("room", "b"), 1);
        tracker.select("room", "a");
        assert_eq!(tracker.unread("room", "b"), 1);
        tracker.select("room", "b");
        assert_eq!(tracker.room_unread("room"), 0);
        incoming(&mut state, "a", "a2", "other");
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 1);
    }

    #[test]
    fn deleting_from_full_window_does_not_count_restored_old_prefix() {
        let mut tracker = UnreadTracker::default();
        let mut state = view(vec![("a", (0..=MAX_SEEN_PER_CHANNEL)
            .map(|id| message(format!("m{id}"), "other")).collect())]);
        tracker.observe(&state);
        assert_eq!(tracker.channels.values().next().unwrap().seen.len(), MAX_SEEN_PER_CHANNEL);
        // m0 was cropped before; deleting m500 reveals it again.
        state.rooms[0].messages.get_mut("a").unwrap().pop();
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 0);
        incoming(&mut state, "a", "new", "other");
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 1);
    }

    #[test]
    fn sender_clock_does_not_suppress_later_visible_messages() {
        let mut tracker = UnreadTracker::default();
        let mut future = message("future", "other");
        future.timestamp_ms = u64::MAX;
        let mut state = view(vec![("a", vec![message("history", "other"), future])]);
        tracker.observe(&state);
        let mut incoming = message("new", "other");
        incoming.timestamp_ms = 0;
        state.rooms[0].messages.get_mut("a").unwrap().insert(1, incoming);
        state.live_message_ids.push("new".into());
        tracker.observe(&state);
        assert_eq!(tracker.unread("room", "a"), 1);
    }

    #[test]
    fn initial_paged_join_history_stays_baseline_through_first_ready() {
        let mut tracker = UnreadTracker::default();
        let mut state = view(vec![("a", vec![message("page1", "other")])]);
        state.rooms[0].connection.phase = "connecting".into();
        tracker.observe(&state);
        state.rooms[0].connection.phase = "syncing".into();
        state.rooms[0].messages.get_mut("a").unwrap().push(message("page2", "other"));
        tracker.observe(&state);
        state.rooms[0].connection.phase = "ready".into();
        state.rooms[0].messages.get_mut("a").unwrap().push(message("last-page", "other"));
        tracker.observe(&state);
        assert_eq!(tracker.room_unread("room"), 0);
        incoming(&mut state, "a", "live", "other");
        tracker.observe(&state);
        assert_eq!(tracker.room_unread("room"), 1);
    }

    #[test]
    fn removed_channels_and_rooms_drop_badges_ids_and_selection() {
        let mut tracker = UnreadTracker::default();
        let mut state = view(vec![("a", vec![]), ("b", vec![])]);
        tracker.observe(&state);
        tracker.select("room", "a");
        incoming(&mut state, "b", "incoming", "other");
        tracker.observe(&state);
        assert_eq!(tracker.room_unread("room"), 1);
        state.rooms[0].channels.retain(|channel| channel.id != "b");
        tracker.observe(&state);
        assert_eq!(tracker.room_unread("room"), 0);
        assert_eq!(tracker.channels.len(), 1);
        state.rooms.clear();
        tracker.observe(&state);
        assert!(tracker.channels.is_empty());
        assert!(tracker.priming_rooms.is_empty());
        assert!(tracker.selected.is_none());
    }

    #[test]
    fn room_and_channel_metadata_have_strict_caps() {
        let mut state = view(vec![]);
        let template = state.rooms.pop().unwrap();
        for room_id in 0..=MAX_TRACKED_ROOMS {
            let mut room = template.clone();
            room.id = format!("room{room_id}");
            room.channels = (0..=MAX_CHANNELS_PER_ROOM).map(|id| ChannelView {
                id: format!("channel{id}"), name: String::new(), kind: ChannelKind::Text,
            }).collect();
            state.rooms.push(room);
        }
        let mut tracker = UnreadTracker::default();
        tracker.observe(&state);
        assert_eq!(tracker.priming_rooms.len(), MAX_TRACKED_ROOMS);
        assert_eq!(tracker.channels.len(), MAX_TRACKED_ROOMS * MAX_CHANNELS_PER_ROOM);
    }
}
