use anyhow::{Context, Result, ensure};
use libp2p::identity;
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use crate::{contracts::Appearance, crypto::RoomSecret, model::{SignedEvent, MAX_ROOM_EVENTS}};

pub struct Store { db: Connection, _profile_lock: std::fs::File }

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        std::fs::create_dir_all(path)?;
        let profile_lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path.join("profile.lock"))?;
        fs2::FileExt::try_lock_exclusive(&profile_lock).context("Этот профиль уже открыт. Для второго узла укажите другой --data-dir")?;
        let db = Connection::open(path.join("volna.sqlite3"))?;
        db.busy_timeout(std::time::Duration::from_secs(3))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL; PRAGMA max_page_count=65536;
            CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY,value BLOB NOT NULL);
            CREATE TABLE IF NOT EXISTS rooms(id TEXT PRIMARY KEY,secret TEXT NOT NULL);
            CREATE TABLE IF NOT EXISTS events(seq INTEGER PRIMARY KEY AUTOINCREMENT,id TEXT UNIQUE NOT NULL,room TEXT NOT NULL,wire BLOB NOT NULL);
            CREATE INDEX IF NOT EXISTS events_room ON events(room,seq);")?;
        let version: Option<Vec<u8>> = db.query_row("SELECT value FROM meta WHERE key='schema'", [], |r| r.get(0)).optional()?;
        ensure!(version.as_deref().is_none_or(|v| v == b"1"), "Профиль создан более новой версией; откройте его прежним приложением");
        db.execute("INSERT OR IGNORE INTO meta VALUES('schema',?1)", [b"1".as_slice()])?;
        Ok(Self { db, _profile_lock: profile_lock })
    }
    pub fn identity(&self) -> Result<identity::Keypair> {
        if let Some(data) = self.meta("identity")? { return identity::Keypair::from_protobuf_encoding(&data).context("Повреждён ключ профиля; новый ключ автоматически не создаётся"); }
        let identity = identity::Keypair::generate_ed25519(); self.set_meta("identity", &identity.to_protobuf_encoding()?)?; Ok(identity)
    }
    pub fn meta(&self, key: &str) -> Result<Option<Vec<u8>>> { Ok(self.db.query_row("SELECT value FROM meta WHERE key=?1", [key], |r| r.get(0)).optional()?) }
    pub fn set_meta(&self, key: &str, value: &[u8]) -> Result<()> { self.db.execute("INSERT INTO meta VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key,value])?; Ok(()) }
    /// Invalid or future appearance values safely use the default. Database
    /// errors still propagate, so a failed read is not silently called a save.
    pub fn appearance(&self) -> Result<Appearance> {
        Ok(self.meta("appearance")?.filter(|bytes| bytes.len() <= 32)
            .and_then(|bytes| serde_json::from_slice::<String>(&bytes).ok())
            .and_then(|name| serde_json::from_value(serde_json::Value::String(name)).ok()).unwrap_or_default())
    }
    pub fn set_appearance(&self, appearance: Appearance) -> Result<()> {
        self.set_meta("appearance", &serde_json::to_vec(&appearance)?)
    }
    pub fn rooms(&self) -> Result<Vec<RoomSecret>> {
        let mut statement = self.db.prepare("SELECT secret FROM rooms ORDER BY id")?;
        let data = statement.query_map([], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        data.into_iter().map(|s| { let room: RoomSecret = serde_json::from_str(&s)?; room.verify()?; Ok(room) }).collect()
    }
    pub fn save_room(&self, room: &RoomSecret) -> Result<()> {
        room.verify()?;
        if let Some(old) = self.rooms()?.iter().find(|r| r.id()==room.id()) {
            ensure!(serde_json::to_vec(&old.descriptor)?==serde_json::to_vec(&room.descriptor)? && old.key==room.key, "Нельзя менять владельца/описание известного сообщества через приглашение");
        }
        self.db.execute("INSERT INTO rooms VALUES(?1,?2) ON CONFLICT(id) DO UPDATE SET secret=excluded.secret", params![room.id(),serde_json::to_string(room)?])?; Ok(())
    }
    pub fn insert(&self, room: &RoomSecret, event: &SignedEvent, wire: &[u8]) -> Result<bool> {
        event.verify(room)?;
        let exists: bool = self.db.query_row("SELECT EXISTS(SELECT 1 FROM events WHERE id=?1)", [&event.body.id], |r| r.get(0))?;
        if exists { return Ok(false); }
        let count: usize = self.db.query_row("SELECT COUNT(*) FROM events WHERE room=?1", [room.id()], |r| r.get(0))?;
        ensure!(count < MAX_ROOM_EVENTS, "Достигнут лимит истории прототипа (20000 событий)");
        self.db.execute("INSERT OR IGNORE INTO events(id,room,wire) VALUES(?1,?2,?3)", params![event.body.id,room.id(),wire])?;
        Ok(true)
    }
    pub fn events(&self, room: &RoomSecret) -> Result<Vec<SignedEvent>> {
        let mut statement = self.db.prepare("SELECT wire FROM events WHERE room=?1 ORDER BY seq")?;
        let data = statement.query_map([room.id()], |r| r.get::<_, Vec<u8>>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
        data.into_iter().map(|wire| SignedEvent::decrypt(room, &wire)).collect()
    }
    pub fn page(&self, room: &str, after: u64) -> Result<(u64, Vec<Vec<u8>>, bool)> {
        ensure!(after <= i64::MAX as u64, "Неверный курсор истории");
        let mut statement = self.db.prepare("SELECT seq,wire FROM events WHERE room=?1 AND seq>?2 ORDER BY seq LIMIT 33")?;
        let rows = statement.query_map(params![room,after], |r| Ok((r.get::<_, u64>(0)?, r.get::<_, Vec<u8>>(1)?)))?;
        let mut cursor = after; let mut bytes = 0; let mut events = vec![]; let mut more = false;
        for row in rows {
            let (seq, wire) = row?;
            if events.len() >= 32 || bytes + wire.len() > 900_000 { more = true; break; }
            bytes += wire.len(); cursor = seq; events.push(wire);
        }
        Ok((cursor,events,more))
    }
}

#[cfg(test)]
mod appearance_tests {
    use super::*;

    struct TestProfile(std::path::PathBuf);

    #[test]
    fn appearance_survives_reopen_and_invalid_metadata_falls_back() {
        let profile = TestProfile(std::env::temp_dir().join(format!("volna-theme-test-{}", uuid::Uuid::new_v4())));
        {
            let store = Store::open(&profile.0).unwrap();
            assert_eq!(store.appearance().unwrap(), Appearance::Signal);
            store.set_appearance(Appearance::Daylight).unwrap();
        }
        {
            let store = Store::open(&profile.0).unwrap();
            assert_eq!(store.appearance().unwrap(), Appearance::Daylight);
            for value in [b"\"future-theme\"".as_slice(), b"null".as_slice(), b"{\"daylight\":null}".as_slice(), &[0xff, 0x00]] {
                store.set_meta("appearance", value).unwrap();
                assert_eq!(store.appearance().unwrap(), Appearance::Signal);
            }
            store.set_appearance(Appearance::Signal).unwrap();
        }
        let store = Store::open(&profile.0).unwrap();
        assert_eq!(store.appearance().unwrap(), Appearance::Signal);
        store.db.execute_batch("PRAGMA query_only=ON").unwrap();
        assert!(store.set_appearance(Appearance::Daylight).is_err());
        assert_eq!(store.appearance().unwrap(), Appearance::Signal);
    }
}
