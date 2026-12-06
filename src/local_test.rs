//! Explicit two-window local test. No devices, external discovery or media join.
//! `new`/`poll` never start work; only `start` creates a fresh LocalChecks/UUID.
//! Seed engines are owned/cancelled/joined; launched GUI windows are independent.
//! Normal engine listeners still bind all interfaces: this is not a firewall sandbox.

use anyhow::{Context, Result, bail, ensure};
use std::{fs, net::{Ipv4Addr, TcpListener, UdpSocket}, path::{Component, Path, PathBuf}, process::{Command as ProcessCommand, Stdio}, sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc::{self, Receiver, TryRecvError}}, thread::{self, JoinHandle}, time::{Duration, Instant}};
use crate::{auto_transport::AutoMode, contracts::{ChannelKind, Command, EngineHandle, UiEvent, ViewState}, crypto::RoomSecret, engine, network::Options};

const PREPARE_LIMIT: Duration = Duration::from_secs(25);
const WAIT_STEP: Duration = Duration::from_millis(25);
const REFRESH_STEP: Duration = Duration::from_millis(400);

pub struct LocalTest { base: PathBuf, job: Option<Job> }
impl LocalTest {
    pub fn new(base: PathBuf) -> Self { Self { base, job: None } }

    pub fn start(&mut self) -> Result<()> {
        ensure!(!self.is_running(), "Локальная проверка уже подготавливается");
        self.job.take();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let base = self.base.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().name("volna-local-test".into()).spawn(move || {
            let result = prepare_and_open(base, &worker_cancel)
                .map_err(|error| clean(&format!("{error:#}"), 512));
            // prepare_and_open owns and drops both seed engines before result.
            let _ = tx.try_send(result);
        }).context("Не удалось запустить подготовку локальной проверки")?;
        self.job = Some(Job { cancel, rx, worker: Some(worker) });
        Ok(())
    }

    pub fn is_running(&self) -> bool {
        self.job.as_ref().and_then(|job| job.worker.as_ref()).is_some_and(|worker| !worker.is_finished())
    }

    pub fn poll(&mut self) -> Option<std::result::Result<String, String>> {
        let result = match self.job.as_ref()?.rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Подготовка локальной проверки аварийно завершилась".into()),
        };
        self.job.take(); // joins only this owned worker, never GUI processes
        Some(result)
    }
}
impl Drop for LocalTest { fn drop(&mut self) { self.job.take(); } }

struct Job { cancel: Arc<AtomicBool>, rx: Receiver<std::result::Result<String, String>>, worker: Option<JoinHandle<()>> }
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

struct Plan { root: PathBuf, alice: PathBuf, bob: PathBuf }
impl Plan {
    fn new(base: &Path, id: uuid::Uuid) -> Result<Self> {
        ensure!(base.is_absolute() && !base.components().any(|c| matches!(c, Component::ParentDir | Component::CurDir)), "Профиль проверки должен иметь абсолютный путь");
        let root = base.join("LocalChecks").join(id.to_string());
        Ok(Self { alice: root.join("alice"), bob: root.join("bob"), root })
    }
    fn create(&self, base: &Path) -> Result<()> {
        check_path(base)?; ensure!(base.is_dir(), "Каталог основного профиля не найден");
        let checks = base.join("LocalChecks"); check_path(&checks)?;
        match fs::create_dir(&checks) { Ok(()) => {}, Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => ensure!(checks.is_dir(), "LocalChecks занят файлом"), Err(error) => return Err(error.into()) }
        check_path(&checks)?;
        // create_dir, never create_dir_all/reuse/overwrite the UUID profile set.
        fs::create_dir(&self.root).context("Не удалось создать новые профили проверки")?;
        check_path(&self.root)?;
        fs::create_dir(&self.alice)?; fs::create_dir(&self.bob)?;
        check_path(&self.alice)?; check_path(&self.bob)?;
        Ok(())
    }
}

struct ReservedPort { tcp: TcpListener, _udp: UdpSocket }
impl ReservedPort {
    fn new() -> Result<Self> {
        for _ in 0..16 {
            let tcp = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).context("Не удалось выбрать локальный TCP порт")?;
            let port = tcp.local_addr()?.port();
            if let Ok(udp) = UdpSocket::bind((Ipv4Addr::LOCALHOST, port)) { return Ok(Self { tcp, _udp: udp }); }
        }
        bail!("Не удалось найти свободный локальный TCP/UDP порт")
    }
    fn port(&self) -> Result<u16> { Ok(self.tcp.local_addr()?.port()) }
}

fn local_options() -> Options {
    Options { no_mdns: true, auto_mode: AutoMode::Disabled, auto_override: true,
        relays: vec![], relay_server: false, relay_only: false, public_addresses: vec![], auto_relay_only: false }
}

struct Seed { handle: EngineHandle, view: Option<ViewState>, label: &'static str }
impl Seed {
    fn new(path: PathBuf, port: u16, label: &'static str) -> Result<Self> {
        let handle = engine::start_with_options(path, port, local_options()).context("Не удалось создать отдельный локальный узел проверки")?;
        Ok(Self { handle, view: None, label })
    }
    fn send(&self, command: Command) -> Result<()> {
        self.handle.commands.try_send(command).map_err(|_| anyhow::anyhow!("Локальный узел {} не принимает команду", self.label))
    }
    fn pump(&mut self) -> Result<()> {
        loop {
            match self.handle.events.try_recv() {
                Ok(UiEvent::Snapshot(view)) => self.view = Some(view),
                Ok(UiEvent::Notice(message)) if message.starts_with("Сетевой узел остановлен:") => bail!("Локальный узел {} остановлен при подготовке", self.label),
                Ok(_) => {},
                Err(TryRecvError::Empty) => return Ok(()),
                Err(TryRecvError::Disconnected) => bail!("Локальный узел {} завершился при подготовке", self.label),
            }
        }
    }
}
impl Drop for Seed { fn drop(&mut self) { self.handle.shutdown(); } }

fn check_cancel(cancel: &AtomicBool) -> Result<()> { ensure!(!cancel.load(Ordering::Acquire), "Подготовка локальной проверки отменена"); Ok(()) }

fn wait_for(
    alice: &mut Seed, bob: &mut Seed, cancel: &AtomicBool, deadline: Instant,
    description: &str, ready: impl Fn(&ViewState, &ViewState) -> Result<bool>,
) -> Result<()> {
    let mut refresh = Instant::now();
    loop {
        check_cancel(cancel)?;
        ensure!(Instant::now() < deadline, "Локальная проверка не подготовилась за 25 секунд: {description}");
        alice.pump()?; bob.pump()?;
        if let (Some(a), Some(b)) = (&alice.view, &bob.view) {
            if ready(a, b)? { return Ok(()); }
        }
        if Instant::now() >= refresh {
            alice.send(Command::Refresh)?; bob.send(Command::Refresh)?;
            refresh = Instant::now() + REFRESH_STEP;
        }
        thread::sleep(WAIT_STEP);
    }
}

fn local_invite(invite: &str, peer: &str, port: u16) -> Result<String> {
    ensure!(port != 0, "Неверный локальный порт");
    let mut room = RoomSecret::from_invite(invite).context("Не удалось прочитать собственное тестовое приглашение")?;
    ensure!(room.descriptor.body.owner == peer, "Приглашение не принадлежит свежему тестовому узлу");
    room.peers = vec![format!("/ip4/127.0.0.1/tcp/{port}/p2p/{peer}")];
    room.internet.clear();
    // Only this fresh own descriptor/secret is re-encoded in memory. No real
    // user's invitation is edited and the string is never logged/saved as text.
    room.invite()
}

fn check_request(view: &ViewState, request: &str) -> Result<()> {
    ensure!(!view.room_open_failed.as_ref().is_some_and(|failed|failed.request_id==request),
        "Локальный узел отказался открыть тестовое сообщество. Проверьте доступ к новым профилям и повторите проверку");
    Ok(())
}

fn prepare_and_open(base: PathBuf, cancel: &AtomicBool) -> Result<String> {
    check_cancel(cancel)?;
    let plan = Plan::new(&base, uuid::Uuid::new_v4())?;
    plan.create(&base)?;
    let executable = std::env::current_exe().context("Не найден путь текущего Volna EXE")?;
    let a_port = ReservedPort::new()?;
    let b_port = ReservedPort::new()?;
    let port_a = a_port.port()?; let port_b = b_port.port()?;
    ensure!(port_a != port_b, "Локальные порты совпали");
    let deadline = Instant::now() + PREPARE_LIMIT;
    check_cancel(cancel)?;
    drop(a_port);
    let mut alice = Seed::new(plan.alice.clone(), port_a, "А")?;
    check_cancel(cancel)?;
    drop(b_port);
    let mut bob = Seed::new(plan.bob.clone(), port_b, "Б")?;
    alice.send(Command::SetAutoNetwork { enabled: false })?;
    bob.send(Command::SetAutoNetwork { enabled: false })?;
    alice.send(Command::SetNickname { nickname: "Тест А".into() })?;
    bob.send(Command::SetNickname { nickname: "Тест Б".into() })?;
    wait_for(&mut alice, &mut bob, cancel, deadline, "ожидание локальных узлов", |a,b| {
        Ok(!a.local_peer.is_empty() && !b.local_peer.is_empty() && a.nickname == "Тест А" && b.nickname == "Тест Б"
            && a.network.auto_mode == "off" && b.network.auto_mode == "off"
            && a.addresses.iter().any(|value| value.contains(&format!("/tcp/{port_a}/p2p/")))
            && b.addresses.iter().any(|value| value.contains(&format!("/tcp/{port_b}/p2p/"))))
    })?;
    let request_a = uuid::Uuid::new_v4().to_string();
    alice.send(Command::CreateCommunity { name: "Локальная проверка".into(), request_id: request_a.clone() })?;
    wait_for(&mut alice, &mut bob, cancel, deadline, "создание тестового сообщества", |a,_| {
        check_request(a, &request_a)?;
        Ok(a.room_opened.as_ref().filter(|r| r.request_id == request_a).is_some_and(|opened|
            a.rooms.iter().any(|room| room.id == opened.room_id && !room.invite.is_empty() && room.channels.iter().any(|c|c.kind==ChannelKind::Voice))))
    })?;
    let a = alice.view.as_ref().context("Нет состояния узла А")?;
    let opened = a.room_opened.as_ref().context("Нет созданного сообщества")?;
    let room = a.rooms.iter().find(|room| room.id == opened.room_id).context("Нет тестового сообщества")?;
    let room_id = room.id.clone();
    let voice_id = room.channels.iter().find(|c|c.kind==ChannelKind::Voice).context("Нет голосового канала")?.id.clone();
    let peer_a = a.local_peer.clone();
    let invite = local_invite(&room.invite, &peer_a, port_a)?;
    let request_b = uuid::Uuid::new_v4().to_string();
    bob.send(Command::Join { invite, request_id: request_b.clone() })?;
    wait_for(&mut alice, &mut bob, cancel, deadline, "синхронизация голосового канала", |a,b| {
        check_request(b, &request_b)?;
        Ok(b.room_opened.as_ref().is_some_and(|opened|opened.request_id==request_b && opened.room_id==room_id)
            && b.rooms.iter().any(|room|room.id==room_id && room.channels.iter().any(|c|c.id==voice_id && c.kind==ChannelKind::Voice))
            && a.connected_peers.contains(&b.local_peer) && b.connected_peers.contains(&peer_a))
    })?;
    // Release SQLite lifetime locks and fixed ports before either GUI reopens.
    drop(bob); drop(alice);
    check_cancel(cancel)?;
    let command_a = gui_command(&executable, &plan.alice, port_a);
    // Only the owner's port is pinned by the invitation. The joining window
    // can choose a fresh port instead of reusing its short-lived seed listener.
    let command_b = gui_command(&executable, &plan.bob, 0);
    let mut command_a = command_a; let mut command_b = command_b;
    let first = command_a.spawn().context("Не удалось открыть тестовое окно А")?;
    drop(first); // Windows GUI is now independently user-owned; never killed here.
    check_cancel(cancel)?;
    let second = command_b.spawn().context("Окно А открыто; второе тестовое окно не удалось открыть")?;
    drop(second);
    Ok("Открыты два тестовых окна Volna: «Тест А» и «Тест Б». В комнате нажмите «Подключиться»; микрофон не включается автоматически. Профили сохранены в LocalChecks.".into())
}

fn gui_command(executable: &Path, profile: &Path, port: u16) -> ProcessCommand {
    let mut command = ProcessCommand::new(executable);
    command.arg("--data-dir").arg(profile).arg("--port").arg(port.to_string())
        .args(["--auto-network", "off", "--no-mdns", "--open-voice"])
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Child-only removal; never mutate the multithreaded parent's environment.
    for (key, _) in std::env::vars_os() {
        if is_webview_key(&key) { command.env_remove(key); }
    }
    for key in ["VOLNA_TRACE", "RUST_LOG", "RUST_BACKTRACE", "WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS",
        "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER", "WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_PIPE_FOR_SCRIPT_DEBUGGER",
        "WEBVIEW2_WAIT_FOR_SCRIPT_DEBUGGER", "VOLNA_TEST_MEDIA", "VOLNA_WEBVIEW_TEST_ARGS"] { command.env_remove(key); }
    if let Some(directory) = executable.parent() { command.current_dir(directory); }
    command
}

fn is_webview_key(key: &std::ffi::OsStr) -> bool {
    key.to_string_lossy().to_ascii_uppercase().starts_with("WEBVIEW2_")
}

fn check_path(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Локальная проверка требует абсолютный путь профиля");
    let mut current = PathBuf::new();
    for part in path.components() {
        ensure!(!matches!(part, Component::ParentDir | Component::CurDir), "Небезопасный путь профиля");
        current.push(part.as_os_str());
        if matches!(part, Component::Prefix(_)) { continue; }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => {
                #[cfg(windows)] { use std::os::windows::fs::MetadataExt; ensure!(metadata.file_attributes() & 0x400 == 0, "Путь проверки содержит reparse point"); }
                #[cfg(not(windows))] ensure!(!metadata.file_type().is_symlink(), "Путь проверки содержит symlink");
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error).context("Не удалось проверить путь локальных профилей"),
        }
    }
    Ok(())
}
fn clean(value: &str, limit: usize) -> String { value.chars().filter(|c|!c.is_control()).take(limit).collect() }

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn canonical_windows_profile_paths_are_accepted() {
        let path=fs::canonicalize(std::env::temp_dir()).expect("existing temp directory");
        check_path(&path).expect("ordinary canonical profile path must remain usable");
    }
    #[test] fn new_and_poll_are_idle_and_do_not_create_profiles() { let mut value=LocalTest::new(PathBuf::from("unused-relative-path")); assert!(!value.is_running()); assert!(value.poll().is_none()); }
    #[test] fn pure_plan_has_one_localchecks_and_two_disjoint_profiles() {
        let base=std::env::temp_dir(); let id=uuid::Uuid::from_u128(123); let plan=Plan::new(&base,id).unwrap();
        assert_eq!(plan.root,base.join("LocalChecks").join(id.to_string())); assert_ne!(plan.alice,plan.bob); assert!(plan.alice.starts_with(&plan.root)&&plan.bob.starts_with(&plan.root));
        assert!(Plan::new(Path::new("relative"),id).is_err());
    }
    #[test] fn options_and_gui_plan_never_enable_public_or_auto_capture() {
        let options=local_options(); assert!(options.no_mdns&&options.auto_override); assert_eq!(options.auto_mode,AutoMode::Disabled); assert!(options.relays.is_empty()&&!options.relay_server&&!options.auto_relay_only);
        let command=gui_command(Path::new("volna.exe"),Path::new("profile"),49152); let args:Vec<_>=command.get_args().map(|a|a.to_string_lossy().to_string()).collect();
        assert!(args.windows(2).any(|p|p[0]=="--auto-network"&&p[1]=="off")); assert!(args.iter().any(|a|a=="--open-voice")); assert!(!args.iter().any(|a|a.contains("fake")||a=="--headless"||a=="--relay"));
        assert!(command.get_envs().any(|(key,value)|key=="VOLNA_TRACE"&&value.is_none()));
    }
    #[test] fn only_fresh_own_invite_contacts_change_to_loopback() {
        let identity=libp2p::identity::Keypair::generate_ed25519(); let peer=identity.public().to_peer_id().to_string();
        let mut room=RoomSecret::create("test only".into(),&identity).unwrap();
        room.peers=vec![format!("/ip4/192.0.2.1/tcp/49151/p2p/{peer}")];
        let input=room.invite().unwrap(); let output=local_invite(&input,&peer,49152).unwrap(); let parsed=RoomSecret::from_invite(&output).unwrap();
        assert!(parsed.id()==room.id() && parsed.key==room.key);
        assert!(serde_json::to_vec(&parsed.descriptor).unwrap()==serde_json::to_vec(&room.descriptor).unwrap());
        assert_eq!(parsed.peers,vec![format!("/ip4/127.0.0.1/tcp/49152/p2p/{peer}")]); assert!(parsed.internet.is_empty());
        assert!(local_invite(&input,"different owner",49152).is_err());
    }
    #[test] fn cancellation_and_correlated_failure_are_explicit() {
        assert!(check_cancel(&AtomicBool::new(true)).is_err());
        let mut view=ViewState::default(); view.room_open_failed=Some(crate::contracts::RoomOpenFailure {request_id:"old".into(),message:"not exposed".into()});
        assert!(check_request(&view,"new").is_ok()); assert!(check_request(&view,"old").is_err());
    }
    #[test] fn all_webview_environment_key_variants_are_scrubbed() {
        for key in ["WEBVIEW2_RELEASE_CHANNELS","webview2_custom_unknown","WebView2_Additional_Browser_Arguments"] { assert!(is_webview_key(std::ffi::OsStr::new(key))); }
        for key in ["PATH","OTHER_WEBVIEW2_ARGS","WEBVIEW2"] { assert!(!is_webview_key(std::ffi::OsStr::new(key))); }
    }
}
