use crate::contracts::{
    Appearance, ChannelKind, ChannelView, Command, EngineHandle, MessageView, Role, RoomView, UiEvent, ViewState,
};
use crate::presentation::UnreadTracker;
use crate::media_bridge::NativeHostLease;
use std::{path::PathBuf, sync::atomic::Ordering};
#[cfg(windows)]
use crate::embedded_media::EmbeddedCall;
#[path = "ui_artwork.rs"]
mod artwork;
use artwork::{Icon, draw_icon, draw_wave};
use eframe::egui::{self, Align, Color32, FontId, Frame, Layout, RichText, Stroke, TextEdit, Vec2};
use std::{collections::{BTreeMap,BTreeSet}, sync::mpsc::TryRecvError, time::Duration};

#[derive(Clone, Copy)]
struct Palette {
    background: Color32, sidebar: Color32, rail: Color32, surface: Color32,
    accent: Color32, muted: Color32, text: Color32, line: Color32, selected: Color32,
    action_text: Color32, warning: Color32, hover: Color32, control: Color32,
    focus: Color32, danger: Color32, danger_soft: Color32,
}
impl Palette {
    fn new(theme: Appearance) -> Self {
        // Agreed review-r2 tokens. UI state and media do not depend on these colors.
        match theme {
            Appearance::Signal => Self {
                background: Color32::from_rgb(16,21,23), sidebar: Color32::from_rgb(24,30,33),
                rail: Color32::from_rgb(16,21,23), surface: Color32::from_rgb(32,40,43),
                accent: Color32::from_rgb(141,228,200), muted: Color32::from_rgb(160,174,167),
                text: Color32::from_rgb(237,243,239), line: Color32::from_rgb(48,58,54),
                selected: Color32::from_rgb(37,62,52), action_text: Color32::from_rgb(16,44,35),
                warning: Color32::from_rgb(236,203,145), hover: Color32::from_rgb(40,51,47),
                control: Color32::from_rgb(109,131,119), focus: Color32::from_rgb(178,243,221),
                danger: Color32::from_rgb(255,172,179), danger_soft: Color32::from_rgb(69,39,46),
            },
            Appearance::Daylight => Self {
                background: Color32::from_rgb(248,246,241), sidebar: Color32::WHITE,
                rail: Color32::from_rgb(248,246,241), surface: Color32::from_rgb(239,236,228),
                accent: Color32::from_rgb(156,69,47), muted: Color32::from_rgb(92,106,97),
                text: Color32::from_rgb(39,51,44), line: Color32::from_rgb(220,215,205),
                selected: Color32::from_rgb(241,224,214), action_text: Color32::WHITE,
                warning: Color32::from_rgb(119,85,30), hover: Color32::from_rgb(233,228,218),
                control: Color32::from_rgb(125,137,127), focus: Color32::from_rgb(136,56,32),
                danger: Color32::from_rgb(168,50,72), danger_soft: Color32::from_rgb(248,227,231),
            },
        }
    }
    fn of(ctx: &egui::Context) -> Self {
        Self::new(if ctx.style().visuals.dark_mode { Appearance::Signal } else { Appearance::Daylight })
    }
}

pub fn run(handle: EngineHandle, screenshot: Option<PathBuf>, profile_dir: PathBuf, open_voice: bool) -> eframe::Result<()> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1400.0, 900.0])
            .with_maximized(true)
            .with_min_inner_size([800.0, 560.0])
            .with_icon(window_icon()),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "Volna",
        options,
        Box::new(move |cc| {
            configure_fonts(&cc.egui_ctx);
            configure_theme(&cc.egui_ctx, Appearance::Signal);
            let mut app=VolnaApp::new(handle,profile_dir,open_voice); app.screenshot=screenshot;
            Ok(Box::new(app))
        }),
    )
}

fn window_icon() -> egui::IconData {
    // Owned, embedded PNG. Decode locally; no runtime path or network dependency.
    match image::load_from_memory_with_format(include_bytes!("../assets/volna.png"),image::ImageFormat::Png) {
        Ok(image) => {
            let rgba=image.into_rgba8();
            egui::IconData{width:rgba.width(),height:rgba.height(),rgba:rgba.into_raw()}
        }
        Err(_) => egui::IconData::default(),
    }
}

fn configure_fonts(ctx: &egui::Context) {
    // OS-owned optional font: read only; never bundle/copy a Windows font.
    let path = std::env::var_os("WINDIR").map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("C:\\Windows")).join("Fonts").join("segoeui.ttf");
    if std::fs::metadata(&path).is_ok_and(|m| m.is_file() && m.len() <= 16 * 1024 * 1024) {
        if let Ok(bytes) = std::fs::read(path) {
            let mut fonts = egui::FontDefinitions::default();
            fonts.font_data.insert("volna-segoe".into(), egui::FontData::from_owned(bytes).into());
            fonts.families.entry(egui::FontFamily::Proportional).or_default().insert(0, "volna-segoe".into());
            ctx.set_fonts(fonts);
        }
    }
}

fn configure_theme(ctx: &egui::Context, theme: Appearance) {
    let p=Palette::new(theme);
    let mut style=(*ctx.style()).clone();
    style.visuals=if theme==Appearance::Signal { egui::Visuals::dark() } else { egui::Visuals::light() };
    style.visuals.panel_fill=p.background;
    style.visuals.window_fill=p.sidebar;
    style.visuals.extreme_bg_color=p.rail;
    style.visuals.text_edit_bg_color=Some(p.surface);
    style.visuals.override_text_color=Some(p.text);
    style.visuals.weak_text_color=Some(p.muted);
    style.visuals.selection.bg_fill=p.selected;
    style.visuals.selection.stroke=Stroke::new(1.0,p.accent);
    style.visuals.hyperlink_color=p.accent;
    style.visuals.widgets.inactive.bg_fill=p.surface;
    style.visuals.widgets.hovered.bg_fill=p.hover;
    style.visuals.widgets.hovered.weak_bg_fill=p.hover;
    style.visuals.widgets.hovered.bg_stroke=Stroke::new(1.0,p.control);
    style.visuals.widgets.hovered.fg_stroke=Stroke::new(1.5,p.text);
    style.visuals.widgets.active.bg_fill=p.selected;
    style.visuals.widgets.inactive.weak_bg_fill=p.surface;
    style.visuals.widgets.inactive.bg_stroke=Stroke::new(1.0,p.control);
    style.visuals.widgets.inactive.fg_stroke=Stroke::new(1.5,p.text);
    style.visuals.widgets.active.bg_stroke=Stroke::new(2.0,p.focus);
    style.visuals.widgets.active.fg_stroke=Stroke::new(1.5,p.accent);
    for visuals in [&mut style.visuals.widgets.inactive,&mut style.visuals.widgets.hovered,&mut style.visuals.widgets.active] {
        visuals.corner_radius=egui::CornerRadius::same(8);
    }
    style.visuals.window_stroke=Stroke::new(1.0,p.line);
    style.visuals.window_corner_radius=egui::CornerRadius::same(20);
    style.visuals.window_fill=p.sidebar;
    style.visuals.faint_bg_color=p.surface;
    style.spacing.item_spacing=Vec2::new(8.0,7.0);
    style.spacing.button_padding=Vec2::new(12.0,8.0);
    style.text_styles.insert(egui::TextStyle::Body,FontId::proportional(15.0));
    style.text_styles.insert(egui::TextStyle::Button,FontId::proportional(14.0));
    style.text_styles.insert(egui::TextStyle::Heading,FontId::proportional(26.0));
    style.text_styles.insert(egui::TextStyle::Small,FontId::proportional(12.0));
    ctx.set_style(style);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dialog { None, Create, Join, Invite, Channel, Settings }

#[derive(Clone)]
enum NavAction { Channel(String, String), Create, Join, Settings }
struct NavItem { title: String, subtitle: String, action: NavAction }

#[derive(Clone)]
struct EditDraft { room: String, message: String, text: String, submitted: Option<(String, std::time::Instant)> }
#[derive(Clone, Copy, Debug, PartialEq)]
enum RoomAction { Create, Join }
struct PendingRoom { request_id: String, submitted: String, action: RoomAction, started: std::time::Instant }
struct PendingDraft { room: String, channel: String, text: String, prior: BTreeSet<String>, started: std::time::Instant }
struct PendingNetworkImport {
    expected_relays: Vec<String>, before: String, edit_revision: u64, started: std::time::Instant,
}

// The only strong native lease lives with its child WebView on the UI thread.
struct NativeCallSurface {
    room: String, channel: String, owner: NativeHostLease, pending_url: Option<String>,
    #[cfg(windows)]
    host: Option<EmbeddedCall>,
    visible: bool, last_bounds: Option<(i32,i32,u32,u32)>,
}
impl Drop for NativeCallSurface {
    fn drop(&mut self) { self.owner.revoke(); }
}
struct PendingCall { request_id: uuid::Uuid, room: String, channel: String, started: std::time::Instant }

struct VolnaApp {
    handle: EngineHandle,
    profile_dir: PathBuf,
    open_voice_requested: bool,
    native_call: Option<NativeCallSurface>,
    pending_call: Option<PendingCall>,
    preload_attempted: BTreeSet<(String,String)>,
    call_error: Option<String>,
    audio_check: crate::audio_check::AudioCheck,
    audio_view: crate::audio_check::CheckView,
    local_test: crate::local_test::LocalTest,
    local_test_status: Option<String>,
    state: ViewState,
    selected_room: Option<String>,
    selected_channel: Option<String>,
    drafts: BTreeMap<String, String>,
    pending_drafts: BTreeMap<String, PendingDraft>,
    search: String,
    search_open: bool,
    focus_search: bool,
    palette_open: bool,
    palette_query: String,
    palette_index: usize,
    palette_focus: bool,
    unread: UnreadTracker,
    invite_copied: Option<std::time::Instant>,
    focused_dialog: Dialog,
    dialog_return_focus: Option<egui::Id>,
    show_members: bool,
    dialog: Dialog,
    community_name: String,
    invite_input: String,
    channel_name: String,
    channel_kind: ChannelKind,
    nickname_input: String,
    address_input: String,
    relay_input: String,
    relay_input_dirty: bool,
    relay_edit_revision: u64,
    pending_network_import: Option<PendingNetworkImport>,
    network_profile_input: String,
    reveal_network_profile: bool,
    settings_tab: usize,
    pending_room: Option<PendingRoom>,
    room_error: Option<(RoomAction, String)>,
    composer_focus: bool,
    ime: CompositionGuard,
    applied_theme: Option<Appearance>,
    members_popup: bool,
    edit: Option<EditDraft>,
    notice: Option<String>,
    disconnected: bool,
    screenshot: Option<std::path::PathBuf>,
    rendered_frames: u32,
    screenshot_requested: bool,
}

impl VolnaApp {
    fn new(handle: EngineHandle, profile_dir: PathBuf, open_voice: bool) -> Self {
        let app = Self {
            handle,
            local_test: crate::local_test::LocalTest::new(profile_dir.clone()),
            profile_dir,
            open_voice_requested: open_voice,
            native_call: None,
            pending_call: None,
            preload_attempted: BTreeSet::new(),
            call_error: None,
            audio_check: crate::audio_check::AudioCheck::new(),
            audio_view: crate::audio_check::CheckView::default(),
            local_test_status: None,
            state: ViewState::default(),
            selected_room: None,
            selected_channel: None,
            drafts: BTreeMap::new(),
            pending_drafts: BTreeMap::new(),
            search: String::new(),
            search_open: false,
            focus_search: false,
            palette_open: false,
            palette_query: String::new(),
            palette_index: 0,
            palette_focus: false,
            unread: UnreadTracker::default(),
            invite_copied: None,
            focused_dialog: Dialog::None,
            dialog_return_focus: None,
            show_members: true,
            dialog: Dialog::None,
            community_name: String::new(),
            invite_input: String::new(),
            channel_name: String::new(),
            channel_kind: ChannelKind::Text,
            nickname_input: String::new(),
            address_input: String::new(),
            relay_input: String::new(),
            relay_input_dirty: false,
            relay_edit_revision: 0,
            pending_network_import: None,
            network_profile_input: String::new(),
            reveal_network_profile: false,
            settings_tab: 0,
            pending_room: None,
            room_error: None,
            composer_focus: false,
            ime: CompositionGuard::default(),
            applied_theme: None,
            members_popup: false,
            edit: None,
            notice: None,
            disconnected: false,
            screenshot: None,
            rendered_frames: 0,
            screenshot_requested: false,
        };
        let _ = app.handle.commands.try_send(Command::Refresh);
        app
    }

    fn send(&mut self, command: Command) -> bool {
        match self.handle.commands.try_send(command) {
            Ok(()) => true,
            Err(error) => {
                self.notice = Some(if matches!(error, tokio::sync::mpsc::error::TrySendError::Closed(_)) {
                    "Ядро остановлено. Ввод остаётся в этом окне; скопируйте его перед перезапуском."
                        .to_owned()
                } else {
                    "Очередь действий занята. Подождите и повторите действие.".to_owned()
                });
                false
            }
        }
    }

    fn receive(&mut self) {
        for _ in 0..128 {
            match self.handle.events.try_recv() {
                Ok(UiEvent::Snapshot(state)) => {
                    self.unread.observe(&state);
                    let completed:Vec<_>=self.pending_drafts.iter().filter(|(_,p)|state.rooms.iter().find(|r|r.id==p.room)
                        .and_then(|r|r.messages.get(&p.channel)).is_some_and(|messages|messages.iter().any(|m|m.author==state.local_peer && m.text==p.text && !p.prior.contains(&m.id))))
                        .map(|(key,_)|key.clone()).collect();
                    for key in completed {
                        if let Some(pending)=self.pending_drafts.remove(&key) {
                            if self.drafts.get(&key)==Some(&pending.text) {self.drafts.insert(key,String::new());}
                        }
                    }
                    // Sticky core result is correlated with the UI's exact request.
                    if let (Some(pending),Some(result))=(&self.pending_room,&state.room_opened) {
                        if pending.request_id==result.request_id && state.rooms.iter().any(|r|r.id==result.room_id) {
                            let action=pending.action;
                            let submitted=pending.submitted.clone();
                            self.selected_room=Some(result.room_id.clone());self.selected_channel=None;
                            self.room_error=None;self.composer_focus=true;
                            self.pending_room=None;
                            if action==RoomAction::Join && self.invite_input.trim()==submitted {
                                self.invite_input.clear();
                                if self.dialog==Dialog::Join {self.dialog=Dialog::None;self.dialog_return_focus=None;}
                            } else if action==RoomAction::Create && self.community_name.trim()==submitted {
                                self.community_name.clear();
                                if self.dialog==Dialog::Create {self.dialog=Dialog::None;self.dialog_return_focus=None;}
                            }
                        }
                    }
                    if let (Some(pending),Some(failed))=(&self.pending_room,&state.room_open_failed) {
                        if pending.request_id==failed.request_id {
                            let message=failed.message.clone();let action=pending.action;
                            self.pending_room=None;self.room_error=Some((action,message));
                        }
                    }
                    let edit_confirmed=self.edit.as_ref().is_some_and(|edit|edit.submitted.as_ref().is_some_and(|(text,_)|
                        state.rooms.iter().find(|r|r.id==edit.room).is_some_and(|r|r.messages.values().flatten().any(|m|m.id==edit.message && m.text==*text))));
                    if edit_confirmed {
                        let unchanged=self.edit.as_ref().is_some_and(|e|e.submitted.as_ref().is_some_and(|(text,_)|e.text==*text));
                        if unchanged {self.edit=None;} else if let Some(edit)=self.edit.as_mut(){edit.submitted=None;}
                    }
                    let import_confirmed=self.pending_network_import.as_ref().is_some_and(|p|state.network.relays==p.expected_relays);
                    if import_confirmed {
                        if let Some(p)=self.pending_network_import.take() {
                            if self.relay_edit_revision==p.edit_revision && self.relay_input==p.before {
                                self.relay_input=state.network.relays.join("\n");self.relay_input_dirty=false;
                            } else {self.relay_input_dirty=true;}
                        }
                    }
                    if self.pending_network_import.is_none() && !self.relay_input_dirty {self.relay_input=state.network.relays.join("\n");}
                    self.state=state;
                    self.repair_selection();
                    if self.open_voice_requested && !self.state.local_peer.is_empty() {
                        self.open_voice_requested=false;
                        if self.state.rooms.len()==1 {
                            let target=self.state.rooms.first().and_then(|r|r.channels.iter().find(|c|c.kind==ChannelKind::Voice).map(|c|(r.id.clone(),c.id.clone())));
                            if let Some((room,channel))=target {self.navigate(room,channel);}
                        }
                    }
                }
                Ok(UiEvent::Notice(message)) => {
                    self.pending_network_import=None;
                    // A transport warning is not a correlated form/message outcome.
                    self.notice=Some(message);
                }
                Ok(UiEvent::OpenCall{request_id,room_id,channel_id,url,owner}) => {
                    // Revoked events may be queued behind a replacement; never leave its newer call.
                    if !owner.alive.load(Ordering::Acquire) { continue; }
                    let expected=self.pending_call.as_ref().is_some_and(|p|p.request_id==request_id&&p.room==room_id&&p.channel==channel_id);
                    if !expected {owner.revoke();continue;}
                    self.pending_call=None;
                    // Engine already left the previous session before issuing this new lease.
                    self.native_call=None;
                    self.call_error=None;
                    self.native_call=Some(NativeCallSurface{
                        room:room_id,channel:channel_id,owner,pending_url:Some(url),
                        #[cfg(windows)]
                        host:None,
                        visible:false,last_bounds:None,
                    });
                }
                Ok(UiEvent::Saved(path)) => self.notice=Some(format!("Файл сохранён: {}",path.display())),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !self.disconnected {
                        self.pending_network_import=None;self.pending_room=None;self.pending_drafts.clear();
                        self.notice=Some("Ядро остановлено. Черновики остаются в открытом окне; скопируйте их перед перезапуском.".into());
                        self.disconnected=true;
                        self.pending_call=None;self.native_call=None;
                    }
                    break;
                }
            }
        }
        if self.pending_call.as_ref().is_some_and(|p|p.started.elapsed()>Duration::from_secs(15)) {
            self.pending_call=None;
            self.call_error=Some("Комната не открылась вовремя. Повторите открытие; устройства не включены.".into());
        }
        // Timers run independently of snapshot arrival. Timeout never cancels core work.
        if self.pending_room.as_ref().is_some_and(|p|p.started.elapsed()>Duration::from_secs(12)) {
            self.pending_room=None;
            self.notice=Some("Результат ещё не подтверждён. Текст сохранён; операция может завершиться позже. Проверьте список сообществ перед повтором.".into());
        }
        if self.pending_network_import.as_ref().is_some_and(|p|p.started.elapsed()>Duration::from_secs(12)) {
            self.pending_network_import=None;
            self.notice=Some("Применение параметров ещё не подтверждено. Проверьте фактический список узлов в диагностике; введённые правки сохранены.".into());
        }
        if self.edit.as_ref().is_some_and(|e|e.submitted.as_ref().is_some_and(|(_,at)|at.elapsed()>Duration::from_secs(12))) {
            if let Some(edit)=self.edit.as_mut(){edit.submitted=None;}
            self.notice=Some("Изменение ещё не подтверждено. Текст оставлен в редакторе; проверьте историю перед повтором.".into());
        }
    }

    fn request_call(&mut self,room:String,channel:String) {
        if self.pending_call.is_some() {return;}
        if self.native_call.as_ref().is_some_and(|s|s.room==room&&s.channel==channel&&s.owner.alive.load(Ordering::Acquire)) {
            self.navigate(room,channel);return;
        }
        self.preload_attempted.insert((room.clone(),channel.clone()));
        let request_id=uuid::Uuid::new_v4();
        if self.send(Command::OpenCall{request_id,room_id:room.clone(),channel_id:channel.clone()}) {
            self.pending_call=Some(PendingCall{request_id,room,channel,started:std::time::Instant::now()});
            self.call_error=None;
        }
    }

    fn leave_native_call(&mut self) {
        self.pending_call=None;
        self.native_call=None; // Revoke and destroy child before asking core to leave.
        self.call_error=None;
        self.send(Command::LeaveVoice);
    }

    fn poll_native_call(&mut self) {
        #[cfg(windows)]
        let failed=self.native_call.as_ref().and_then(|s|s.host.as_ref()).and_then(|h|h.take_failure());
        #[cfg(not(windows))]
        let failed:Option<String>=None;
        if let Some(error)=failed {
            self.native_call=None;
            self.call_error=Some(error);
            if self.pending_call.is_none() {self.send(Command::LeaveVoice);}
        } else if self.native_call.as_ref().is_some_and(|s|!s.owner.alive.load(Ordering::Acquire)) {
            // A newer core owner may have revoked this one. Do not leave that newer session.
            self.native_call=None;
        }
    }

    fn sync_native_call(&mut self,ctx:&egui::Context,frame:&eframe::Frame,bounds:Option<egui::Rect>) {
        #[cfg(windows)]
        {
            let Some(surface)=self.native_call.as_mut() else {return;};
            if !surface.owner.alive.load(Ordering::Acquire) {return;}
            let bounds=bounds.map(|r|r.intersect(ctx.content_rect())).filter(|r|r.width()>1.0&&r.height()>1.0);
            let mut error=None;
            if let Some(rect)=bounds {
                let scale=ctx.pixels_per_point();
                let physical=((rect.left()*scale).round().max(0.0) as i32,
                    (rect.top()*scale).round().max(0.0) as i32,
                    (rect.width()*scale).round().max(1.0) as u32,
                    (rect.height()*scale).round().max(1.0) as u32);
                let native_bounds=wry::Rect{
                    position:wry::dpi::PhysicalPosition::new(physical.0,physical.1).into(),
                    size:wry::dpi::PhysicalSize::new(physical.2,physical.3).into(),
                };
                if surface.host.is_none() {
                    if let Some(url)=surface.pending_url.take() {
                        match EmbeddedCall::new(frame,&url,self.profile_dir.join("MediaWebView2"),native_bounds,surface.owner.alive.clone()) {
                            Ok(host)=>surface.host=Some(host),
                            Err(cause)=>{
                                // Host errors at this boundary expose only a safe top-level reason.
                                // Never format the source chain: it may contain a private local URL.
                                let reason:String=cause.to_string().chars().filter(|ch|!ch.is_control()).take(512).collect();
                                error=Some(format!("Не удалось открыть встроенную комнату: {reason}. Устройства не включены."));
                            }
                        }
                    }
                }
                if error.is_none() && (!surface.visible||surface.last_bounds!=Some(physical)) {
                    if let Some(host)=surface.host.as_ref() {
                        match host.show_bounds(native_bounds) {
                            Ok(())=>{surface.visible=true;surface.last_bounds=Some(physical);}
                            Err(_)=>error=Some("Встроенная комната недоступна. Закройте её и попробуйте снова.".to_owned()),
                        }
                    }
                }
            } else if surface.visible {
                if let Some(host)=surface.host.as_ref() {
                    if host.hide().is_err() {error=Some("Не удалось скрыть встроенную комнату. Звонок остановлен.".to_owned());}
                }
                surface.visible=false;
            }
            if let Some(error)=error {
                self.native_call=None;self.call_error=Some(error);
                if self.pending_call.is_none() {self.send(Command::LeaveVoice);}
            }
        }
        #[cfg(not(windows))]
        {
            let _=(ctx,frame,bounds);
            if self.native_call.take().is_some() {
                self.call_error=Some("Встроенные звонки в этой сборке доступны только в Windows.".into());
                self.send(Command::LeaveVoice);
            }
        }
    }

    fn hide_native_before_popup(&mut self) {
        #[cfg(windows)]
        {
            let mut failed=false;
            if let Some(surface)=self.native_call.as_mut() {
                if surface.visible {
                    if let Some(host)=surface.host.as_ref(){failed=host.hide().is_err();}
                    surface.visible=false;
                }
            }
            if failed {
                self.native_call=None;
                self.call_error=Some("Не удалось скрыть комнату. Звонок остановлен.".into());
                if self.pending_call.is_none(){self.send(Command::LeaveVoice);}
            }
        }
    }

    fn repair_selection(&mut self) {
        let selected_exists = self.state.rooms.iter().any(|room| {
            self.selected_room.as_deref() == Some(room.id.as_str())
        });
        if !selected_exists {
            self.selected_room = self.state.rooms.first().map(|room| room.id.clone());
            self.selected_channel = None;
        }
        // Compute the selection before mutating it so no room reference lives
        // across the assignment.
        let next_channel = self.room().and_then(|room| {
            if room.channels.iter().any(|channel| {
                self.selected_channel.as_deref() == Some(channel.id.as_str())
            }) {
                self.selected_channel.clone()
            } else {
                room.channels.first().map(|channel| channel.id.clone())
            }
        });
        self.selected_channel = next_channel;
        self.mark_selected_read();
    }

    fn room(&self) -> Option<&RoomView> {
        self.state.rooms.iter().find(|room| {
            self.selected_room.as_deref() == Some(room.id.as_str())
        })
    }


    fn open_settings(&mut self) {
        self.hide_native_before_popup();
        self.nickname_input = self.state.nickname.clone();
        if self.pending_network_import.is_none() {
            self.relay_input = self.state.network.relays.join("\n");
            self.relay_input_dirty = false;
        }
        self.settings_tab = 0;
        self.dialog = Dialog::Settings;
    }

    fn mark_selected_read(&mut self) {
        if let (Some(room), Some(channel)) = (self.selected_room.as_deref(), self.selected_channel.as_deref()) { self.unread.select(room, channel); }
    }
    fn navigate(&mut self,room:String,channel:String){self.selected_room=Some(room);self.selected_channel=Some(channel);self.composer_focus=true;self.mark_selected_read();}
    fn shortcuts(&mut self,ctx:&egui::Context){
        if self.ime.blocks_submit() { return; }
        if ctx.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::Escape)){
            if self.notice.is_some(){self.notice=None;}else if self.edit.is_some(){self.edit=None;}else if self.dialog!=Dialog::None{self.dialog=Dialog::None;}else if self.palette_open{self.palette_open=false;}else{self.search.clear();self.search_open=false;}
        }
        let main=self.dialog==Dialog::None&&self.edit.is_none()&&self.notice.is_none();
        if ctx.input_mut(|i|i.consume_key(egui::Modifiers::COMMAND,egui::Key::K))&&main{self.palette_open=!self.palette_open;self.palette_query.clear();self.palette_index=0;self.palette_focus=true;}
        if ctx.input_mut(|i|i.consume_key(egui::Modifiers::COMMAND,egui::Key::F))&&main{self.search_open=true;self.focus_search=true;self.palette_open=false;}
    }

    fn community_rail(&mut self,ctx:&egui::Context){
        let p=Palette::of(ctx);
        egui::SidePanel::left("communities").exact_width(72.0).resizable(false).show_separator_line(false)
            .frame(Frame::new().fill(p.rail).inner_margin(10)).show(ctx,|ui|{
            let(rect,r)=ui.allocate_exact_size(Vec2::splat(52.0),egui::Sense::click());draw_wave(ui.painter(),rect.shrink(12.0),p.accent);
            if r.on_hover_text("Volna · быстрый переход Ctrl+K").clicked(){self.palette_open=true;self.palette_focus=true;}
            ui.add_space(10.0);ui.separator();ui.add_space(10.0);
            let rooms:Vec<_>=self.state.rooms.iter().map(|r|(r.id.clone(),r.name.clone(),r.connection.phase.clone())).collect();
            egui::ScrollArea::vertical().id_salt("community_scroll").max_height((ui.available_height()-132.0).max(60.0)).show(ui,|ui|{
                for(id,name,phase)in rooms{
                    let selected=self.selected_room.as_deref()==Some(id.as_str());
                    let(rect,r)=ui.allocate_exact_size(Vec2::splat(52.0),egui::Sense::click());
                    ui.painter().rect_filled(rect.shrink(3.0),if selected{14}else{23},if selected{p.accent}else if r.hovered(){p.hover}else{p.surface});
                    if selected{ui.painter().rect_filled(egui::Rect::from_min_size(egui::pos2(rect.left()-8.0,rect.center().y-10.0),Vec2::new(3.0,20.0)),2,p.accent);}
                    ui.painter().text(rect.center(),egui::Align2::CENTER_CENTER,initials(&name),FontId::proportional(16.0),if selected{p.action_text}else{p.text});
                    let count=self.unread.room_unread(&id);if count>0{badge(ui,egui::pos2(rect.right()-3.0,rect.top()+8.0),count);}
                    r.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::Button,true,selected,&name));
                    if r.on_hover_text(format!("{}\n{}",name,connection_label(&phase,p).0)).clicked(){
                        let first=self.state.rooms.iter().find(|r|r.id==id).and_then(|r|r.channels.first()).map(|c|c.id.clone());
                        self.selected_room=Some(id);self.selected_channel=first;self.mark_selected_read();
                    }
                    ui.add_space(6.0);
                }
            });
            ui.add_space(8.0);ui.separator();ui.add_space(9.0);ui.vertical_centered(|ui|{
                if icon_button(ui,Icon::Plus,"Создать сообщество",false).clicked(){self.dialog=Dialog::Create;}
                if icon_button(ui,Icon::Invite,"Вступить по приглашению",false).clicked(){self.dialog=Dialog::Join;}
                if icon_button(ui,Icon::Search,"Быстрый переход · Ctrl+K",self.palette_open).clicked(){self.palette_open=true;self.palette_focus=true;}
            });
        });
    }

    fn channel_sidebar(&mut self,ctx:&egui::Context,room:Option<&RoomView>){
        let p=Palette::of(ctx);
        egui::SidePanel::left("channels").exact_width(232.0).resizable(false).show_separator_line(false).frame(Frame::new().fill(p.sidebar).inner_margin(0)).show(ctx,|ui|{
            egui::TopBottomPanel::bottom("profile_strip").frame(Frame::new().fill(p.rail).inner_margin(12)).show_inside(ui,|ui|{
                let current=self.native_call.as_ref().map(|s|(s.room.clone(),s.channel.clone())).or_else(||self.state.voice.clone());
                if let Some((room_id,channel_id))=current {
                    let joined=self.state.voice.as_ref().is_some_and(|(r,c)|r==&room_id&&c==&channel_id);
                    let label=self.state.rooms.iter().find(|r|r.id==room_id).and_then(|r|r.channels.iter().find(|c|c.id==channel_id)).map(|c|c.name.clone()).unwrap_or_else(||"Голосовая комната".into());
                    ui.horizontal(|ui|{
                        draw_small_icon(ui,Icon::Voice,if joined{p.accent}else{p.muted});
                        ui.label(RichText::new(compact(&label,12)).size(12.0));
                        if ui.small_button("Вернуться").clicked(){self.navigate(room_id.clone(),channel_id.clone());}
                    });
                    ui.small(if joined{"Вы в звонке"}else{"Комната открыта · вход по кнопке"});
                    ui.horizontal(|ui|{
                        if joined {
                            if icon_button(ui,if self.state.muted{Icon::MicOff}else{Icon::Mic},if self.state.muted{"Микрофон выключен · включить"}else{"Микрофон включён · выключить"},!self.state.muted).clicked(){self.send(Command::SetMute(!self.state.muted));}
                            if icon_button(ui,if self.state.deafened{Icon::SoundOff}else{Icon::Sound},if self.state.deafened{"Звук выключен · включить"}else{"Звук включён · выключить"},!self.state.deafened).clicked(){self.send(Command::SetDeafen(!self.state.deafened));}
                        }
                        if icon_button(ui,Icon::Hangup,"Закрыть комнату и выйти",false).clicked(){self.leave_native_call();}
                    });ui.add_space(6.0);ui.separator();ui.add_space(7.0);
                }
                ui.horizontal(|ui|{
                    avatar(ui,&self.state.nickname,p.accent,32.0);
                    ui.vertical(|ui|{
                        ui.add_sized([116.0,18.0],egui::Label::new(RichText::new(if self.state.nickname.is_empty(){"Ваш профиль"}else{&self.state.nickname}).size(13.0).strong()).truncate());
                        ui.small(RichText::new(if self.state.connected_peers.is_empty(){"Локальный профиль".into()}else{format!("Связей: {}",self.state.connected_peers.len())}).size(10.0).color(p.muted));
                    });if icon_button(ui,Icon::Settings,"Настройки",false).clicked(){self.open_settings();}
                });
            });
            Frame::new().inner_margin(16).show(ui,|ui|{ui.set_min_height(48.0);ui.small(RichText::new("ВАШЕ СООБЩЕСТВО").size(10.0).color(p.muted));ui.horizontal(|ui|{
                ui.add_sized([(ui.available_width()-44.0).max(80.0),27.0],egui::Label::new(RichText::new(room.map_or("Ваши сообщества",|r|r.name.as_str())).size(17.0).strong()).truncate());
                if room.is_some()&&icon_button(ui,Icon::ChevronDown,"Приглашение",false).clicked(){self.dialog=Dialog::Invite;self.invite_copied=None;}
            });});ui.separator();
            Frame::new().inner_margin(12).show(ui,|ui|{
                if let Some(room)=room{
                    if action_button(ui,Icon::Invite,"Пригласить друга",false).clicked(){self.dialog=Dialog::Invite;self.invite_copied=None;}
                    ui.add_space(8.0);let(label,color)=connection_label(&room.connection.phase, p);ui.horizontal(|ui|{status_dot(ui,color);ui.label(RichText::new(label).size(11.0).color(color));}).response.on_hover_text(&room.connection.detail);
                    if room.connection.can_retry&&ui.small_button("Повторить подключение").clicked(){self.send(Command::RetryConnection{room_id:room.id.clone()});}
                    if room.connection.phase=="stale"&&ui.small_button("Новое приглашение").clicked(){self.dialog=Dialog::Join;}
                    ui.add_space(14.0);egui::ScrollArea::vertical().id_salt("channel_scroll").auto_shrink([false,false]).show(ui,|ui|{
                        for kind in[ChannelKind::Text,ChannelKind::Voice]{
                            ui.horizontal(|ui|{ui.label(RichText::new(if kind==ChannelKind::Text{"ТЕКСТОВЫЕ КАНАЛЫ"}else{"ГОЛОСОВЫЕ"}).size(10.0).strong().color(p.muted));ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                                if room.owner==self.state.local_peer&&icon_button(ui,Icon::Plus,"Создать канал",false).clicked(){self.channel_kind=kind;self.dialog=Dialog::Channel;}
                            });});
                            for channel in room.channels.iter().filter(|c|c.kind==kind){let selected=self.selected_channel.as_deref()==Some(channel.id.as_str());let count=self.unread.unread(&room.id,&channel.id);
                                if nav_row(ui,&channel.name,if kind==ChannelKind::Text{Icon::Hash}else{Icon::Voice},selected,count).clicked(){self.navigate(room.id.clone(),channel.id.clone());}
                            }ui.add_space(20.0);
                        }
                    });
                }else{ui.add_space(14.0);ui.label(RichText::new("Место для своих.").size(16.0).strong());ui.weak("Создайте сообщество или присоединитесь к друзьям.");ui.add_space(16.0);if ui.button("Создать сообщество").clicked(){self.dialog=Dialog::Create;}if ui.button("Вставить приглашение").clicked(){self.dialog=Dialog::Join;}}
            });
        });
    }

    fn member_panel(&mut self,ctx:&egui::Context,room:&RoomView){
        let p=Palette::of(ctx);
        if ctx.content_rect().width()<1120.0{
            if self.members_popup{
                let mut open=true;
                egui::Window::new("Участники").id(egui::Id::new("members_popup")).open(&mut open).collapsible(false).default_width(260.0)
                    .show(ctx,|ui|self.render_members(ui,room));
                self.members_popup=open;
            }
        }else if self.show_members{
            self.members_popup=false;
            egui::SidePanel::right("members").exact_width(220.0).resizable(false).show_separator_line(false)
                .frame(Frame::new().fill(p.sidebar).inner_margin(16)).show(ctx,|ui|self.render_members(ui,room));
        }
    }

    fn render_members(&mut self,ui:&mut egui::Ui,room:&RoomView){
        let p=Palette::of(ui.ctx());
        ui.add_space(10.0);ui.label(RichText::new(format!("УЧАСТНИКИ · {}",room.members.len())).size(11.0).color(p.muted).strong());ui.add_space(18.0);
        egui::ScrollArea::vertical().id_salt(("member_list",&room.id)).max_height(ui.available_height().max(120.0)).show(ui,|ui|{
            for member in &room.members{
                let connected=self.state.connected_peers.contains(&member.peer_id);let own=member.peer_id==self.state.local_peer;
                let response=ui.horizontal(|ui|{
                    let color=identity_color(&member.peer_id,ui.ctx());let rect=avatar(ui,&member.name,color,32.0);
                    if connected{ui.painter().circle_filled(egui::pos2(rect.right()-2.0,rect.bottom()-2.0),4.0,p.accent);}
                    ui.vertical(|ui|{
                        ui.add_sized([136.0,19.0],egui::Label::new(RichText::new(format!("{}{}",member.name,if own{" (вы)"}else{""})).size(13.0)).truncate());
                        ui.small(RichText::new(match member.role{Role::Owner=>"Владелец",Role::Moderator=>"Модератор · без прав",Role::Member=>if connected{"Есть соединение"}else{"Участник"}}).size(11.0).color(p.muted));
                    });
                }).response;
                response.clone().on_hover_text(format!("{}\n{}",member.peer_id,if connected{"Подтверждённое соединение с устройством"}else{"Доступность не подтверждена"}));
                response.context_menu(|ui|{
                    if ui.button("Скопировать Peer ID").clicked(){ui.ctx().copy_text(member.peer_id.clone());ui.close();}
                    if room.owner==self.state.local_peer&&member.peer_id!=room.owner{
                        ui.separator();ui.small("Модератор — информационная метка без прав.");
                        for(role,label)in[(Role::Member,"Участник"),(Role::Moderator,"Метка модератора")]{
                            if ui.add_enabled(member.role!=role,egui::Button::new(label)).clicked(){
                                self.send(Command::SetRole{room_id:room.id.clone(),peer_id:member.peer_id.clone(),role});ui.close();
                            }
                        }
                    }
                });ui.add_space(12.0);
            }
        });
    }

    fn channel_header(&mut self,ctx:&egui::Context,room:Option<&RoomView>,channel:Option<&ChannelView>){
        let p=Palette::of(ctx);
        egui::TopBottomPanel::top("channel_header").exact_height(72.0).resizable(false)
            .frame(Frame::new().fill(p.background).stroke(Stroke::new(1.0,p.line)).inner_margin(egui::Margin::symmetric(22,12))).show(ctx,|ui|{
            ui.horizontal(|ui|{
                if let Some(channel)=channel {
                    draw_small_icon(ui,if channel.kind==ChannelKind::Text{Icon::Hash}else{Icon::Voice},p.muted);
                } else {
                    let(rect,_)=ui.allocate_exact_size(Vec2::splat(30.0),egui::Sense::hover());
                    draw_wave(ui.painter(),rect,p.accent);
                }
                let tools=if room.is_some(){132.0}else{0.0};
                let width=(ui.available_width()-tools).max(64.0);
                ui.allocate_ui_with_layout(Vec2::new(width,42.0),Layout::top_down(Align::Min),|ui|{
                    ui.set_min_width(width);ui.set_max_width(width);ui.spacing_mut().item_spacing.y=2.0;
                    ui.add(egui::Label::new(RichText::new(channel.map_or("Volna",|c|c.name.as_str())).size(17.0).strong()).halign(Align::Min).truncate());
                    ui.add(egui::Label::new(RichText::new(if channel.is_some_and(|c|c.kind==ChannelKind::Voice){"Ваши голоса. Одна комната."}else if room.is_some(){"Место для своих разговоров"}else{"Свои люди. Своя волна."}).size(12.0).color(p.muted)).halign(Align::Min).truncate());
                });
                if room.is_some(){
                    ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                        if icon_button(ui,Icon::Invite,"Пригласить друга",false).clicked(){self.dialog=Dialog::Invite;self.invite_copied=None;}
                        let narrow=ctx.content_rect().width()<1120.0;
                        if icon_button(ui,Icon::People,"Участники сообщества",if narrow{self.members_popup}else{self.show_members}).clicked(){
                            if narrow{self.members_popup=!self.members_popup;}else{self.show_members=!self.show_members;}
                        }
                        if ui.add_enabled_ui(channel.is_some_and(|c|c.kind==ChannelKind::Text),|ui|
                            icon_button(ui,Icon::Search,"Поиск в канале · Ctrl+F",self.search_open)).inner.clicked(){
                            self.search_open=true;self.focus_search=true;
                        }
                    });
                }
            });
        });
        if channel.is_some_and(|c|c.kind==ChannelKind::Text) && (self.search_open||!self.search.is_empty()){
            egui::TopBottomPanel::top("search_panel").frame(Frame::new().fill(p.background).inner_margin(egui::Margin::symmetric(22,8))).show(ctx,|ui|{
                ui.horizontal(|ui|{
                    let width=(ui.available_width()-48.0).max(100.0);
                    let r=ui.add_sized([width,36.0],TextEdit::singleline(&mut self.search).id_salt("channel_search").hint_text("Найти сообщение, автора или файл…").char_limit(256));
                    if self.focus_search{r.request_focus();self.focus_search=false;}
                    if icon_button(ui,Icon::Close,"Закрыть поиск · Esc",false).clicked(){self.search.clear();self.search_open=false;}
                });
                ui.small(RichText::new("Последние 500 сообщений выбранного канала на этом устройстве").color(p.muted));
            });
        }
    }

    fn connection_strip(&mut self,ctx:&egui::Context,room:&RoomView){
        let p=Palette::of(ctx);
        egui::TopBottomPanel::top("room_connection").frame(Frame::new().fill(p.background).inner_margin(egui::Margin::symmetric(22,8))).show(ctx,|ui|{
            let phase=if self.disconnected{"offline"}else{room.connection.phase.as_str()};
            let(label,color)=connection_label(phase,p);
            ui.horizontal_wrapped(|ui|{
                draw_small_icon(ui,if phase=="offline"||phase=="stale"{Icon::Offline}else{Icon::Link},color);
                ui.label(RichText::new(if self.disconnected{"Приложение потеряло связь с ядром"}else{label}).size(12.0).color(color))
                    .on_hover_text(&room.connection.detail);
                if ui.available_width()>350.0 {
                    ui.label(RichText::new(connection_hint(phase)).size(11.0).color(p.muted));
                }
                if room.connection.can_retry&&!self.disconnected&&ui.small_button("Повторить").clicked(){
                    self.send(Command::RetryConnection{room_id:room.id.clone()});
                }
                if phase=="stale"&&ui.small_button("Вставить новое приглашение").clicked(){self.dialog=Dialog::Join;}
            });
        });
    }

    fn composer(&mut self,ctx:&egui::Context,room:&RoomView,channel:&ChannelView) {
        if channel.kind!=ChannelKind::Text{return;}
        let p=Palette::of(ctx);
        egui::TopBottomPanel::bottom("composer").frame(Frame::new().fill(p.background).inner_margin(egui::Margin::symmetric(22,14))).show(ctx,|ui|{
            let key=format!("{}:{}",room.id,channel.id);
            let mut draft=self.drafts.get(&key).cloned().unwrap_or_default();
            let pending=self.pending_drafts.contains_key(&key);
            let enabled=!self.disconnected && self.dialog==Dialog::None && self.edit.is_none() && self.notice.is_none() && !self.palette_open;
            let mut input_focused=false;
            let response=Frame::new().fill(p.surface).corner_radius(10).stroke(Stroke::new(1.0,p.control)).inner_margin(14).show(ui,|ui|{
                ui.add_enabled_ui(enabled,|ui|{
                    let editor=egui::ScrollArea::vertical().id_salt(("compose_scroll",&key)).max_height(136.0).show(ui,|ui|
                        ui.add(TextEdit::multiline(&mut draft).id_salt(("draft",&key)).hint_text(format!("Написать в #{}",channel.name))
                            .desired_rows(2).desired_width(f32::INFINITY).char_limit(4000).frame(false)
                            .return_key(egui::KeyboardShortcut::new(egui::Modifiers::SHIFT,egui::Key::Enter)))).inner;
                    if self.composer_focus&&enabled {editor.request_focus();self.composer_focus=false;}
                    // IME Enter confirms composition, including the frame carrying Commit.
                    let enter=editor.has_focus()&&!self.ime.blocks_submit()&&ui.input(|i|i.key_pressed(egui::Key::Enter)&&!i.modifiers.shift&&!i.modifiers.ctrl);
                    let can_send=!draft.trim().is_empty()&&!pending&&!self.ime.blocks_submit();
                    ui.horizontal(|ui|{
                        if icon_button(ui,Icon::Attachment,"Прикрепить файл · до 256 КиБ",false).clicked(){
                            self.hide_native_before_popup();
                            if let Some(path)=rfd::FileDialog::new().pick_file(){self.send(Command::SendFile{room_id:room.id.clone(),channel_id:channel.id.clone(),path});}
                        }
                        if !pending&&ui.available_width()>420.0{ui.small(RichText::new("Enter — отправить · Shift+Enter — строка").color(p.muted));}
                        ui.with_layout(Layout::right_to_left(Align::Center),|ui|{
                            let clicked=ui.add_enabled_ui(can_send,|ui|action_button(ui,Icon::Send,"Отправить",true)).inner.clicked();
                            if (clicked||enter)&&can_send&&self.send(Command::SendMessage{room_id:room.id.clone(),channel_id:channel.id.clone(),text:draft.clone()}){
                                let prior=room.messages.get(&channel.id).into_iter().flatten().map(|m|m.id.clone()).collect();
                                self.pending_drafts.insert(key.clone(),PendingDraft{room:room.id.clone(),channel:channel.id.clone(),text:draft.clone(),prior,started:std::time::Instant::now()});
                                editor.request_focus();
                            }
                            if pending{ui.small(RichText::new("Сохраняем на устройстве…").color(p.muted));}
                        });
                    });
                    if self.pending_drafts.get(&key).is_some_and(|p|p.started.elapsed()>Duration::from_secs(10))
                        &&ui.small_button("Снять ожидание, оставить черновик").on_hover_text("Операция может завершиться позже. Проверьте историю перед повтором.").clicked(){self.pending_drafts.remove(&key);}
                    input_focused=editor.has_focus();
                });
            });
            if input_focused{ui.painter().rect_stroke(response.response.rect,10,Stroke::new(1.5,p.focus),egui::StrokeKind::Inside);}
            // The input remains editable while a previous version waits for local commit.
            if response.response.hovered(){response.response.clone().on_hover_text("Черновик хранится в этом окне до закрытия. Отправка подтверждается локальным сохранением; это не квитанция о доставке.");}
            self.drafts.insert(key,draft);
            ui.add_space(5.0);
            ui.horizontal_wrapped(|ui|{
                ui.label(RichText::new("Вложения до 256 КиБ").size(11.0).color(p.muted));
                ui.label(RichText::new("· Черновики в этом окне").size(11.0).color(p.muted));
            });
        });
    }

    fn messages(&mut self,ui:&mut egui::Ui,room:&RoomView,channel:&ChannelView){
        let p=Palette::of(ui.ctx());
        let messages=room.messages.get(&channel.id).map(Vec::as_slice).unwrap_or_default();
        let query=self.search.trim().to_lowercase();
        let filtered:Vec<_>=messages.iter().filter(|m|query.is_empty()||m.text.to_lowercase().contains(&query)
            ||m.author_name.to_lowercase().contains(&query)||m.attachment.as_ref().is_some_and(|f|f.name.to_lowercase().contains(&query))).collect();
        if !query.is_empty(){ui.small(RichText::new(format!("Найдено: {} · последние 500 сообщений на этом устройстве",filtered.len())).color(p.muted));ui.add_space(7.0);}
        egui::ScrollArea::vertical().id_salt(("messages",&room.id,&channel.id)).auto_shrink([false,false]).stick_to_bottom(query.is_empty()).show(ui,|ui|{
            ui.set_width(ui.available_width());ui.add_space(18.0);
            if filtered.is_empty(){
                ui.add_space(38.0);
                draw_small_icon(ui,if query.is_empty(){Icon::Hash}else{Icon::Search},p.accent);
                ui.add_space(12.0);
                ui.heading(if query.is_empty(){format!("Начало #{}",channel.name)}else{"Ничего не найдено".into()});
                ui.add_space(5.0);
                ui.weak(if query.is_empty(){"Поздоровайтесь с участниками. История появится здесь."}else{"Попробуйте другое слово, имя или название файла."});
                if !query.is_empty()&&ui.button("Очистить поиск").clicked(){self.search.clear();}
            }
            let mut previous:Option<&MessageView>=None;
            for message in filtered{
                let day=message.timestamp_ms/86_400_000;
                let compact=previous.is_some_and(|m|query.is_empty()&&m.author==message.author&&m.timestamp_ms/86_400_000==day
                    &&message.timestamp_ms.saturating_sub(m.timestamp_ms)<=300_000);
                if previous.is_none_or(|m|m.timestamp_ms/86_400_000!=day){
                    ui.add_space(14.0);date_divider(ui,&utc_date(message.timestamp_ms));ui.add_space(10.0);
                }
                ui.push_id(&message.id,|ui|self.message(ui,room,message,compact));
                ui.add_space(if compact{3.0}else{13.0});previous=Some(message);
            }
            ui.add_space(12.0);
        });
    }

    fn message(&mut self,ui:&mut egui::Ui,room:&RoomView,message:&MessageView,compact:bool){
        let p=Palette::of(ui.ctx());let own=message.author==self.state.local_peer;let owner=room.owner==self.state.local_peer;
        let response=ui.horizontal_top(|ui|{
            if compact{
                ui.allocate_ui(Vec2::new(34.0,18.0),|ui|{
                    ui.label(RichText::new(short_time(message.timestamp_ms)).size(9.0).color(p.muted)).on_hover_text(format_time(message.timestamp_ms));
                });
            }else{let color=if own{p.accent}else{identity_color(&message.author,ui.ctx())};avatar(ui,&message.author_name,color,34.0);}
            ui.vertical(|ui|{
                ui.set_max_width(ui.available_width().min(640.0));
                if !compact{
                    ui.horizontal_wrapped(|ui|{
                        ui.label(RichText::new(&message.author_name).strong().color(if own{p.accent}else{p.text})).on_hover_text(&message.author);
                        if own{ui.small(RichText::new("вы").size(11.0).color(p.muted));}
                        ui.small(RichText::new(format_time(message.timestamp_ms)).color(p.muted));
                        if message.edited{ui.small(RichText::new("изменено").color(p.muted));}
                    });
                }
                if !message.text.is_empty(){ui.add_space(3.0);ui.add(egui::Label::new(RichText::new(&message.text).size(15.0)).wrap().selectable(true));}
                if compact&&message.edited{ui.small(RichText::new("изменено").color(p.muted));}
                if let Some(file)=&message.attachment{
                    ui.add_space(5.0);
                    Frame::new().fill(p.surface).corner_radius(9).stroke(Stroke::new(1.0,p.line)).inner_margin(12).show(ui,|ui|{
                        ui.horizontal_wrapped(|ui|{
                            draw_small_icon(ui,Icon::File,p.muted);ui.label(RichText::new(&file.name).strong());ui.small(format_size(file.size));
                            if ui.add_enabled(file.available,egui::Button::new("Сохранить…").small()).on_hover_text(if file.available{"Выбрать место сохранения"}else{"Файл ещё не получен на этом устройстве"}).clicked(){
                                self.hide_native_before_popup();
                                if let Some(path)=rfd::FileDialog::new().set_file_name(safe_file_hint(&file.name)).save_file(){
                                    self.send(Command::SaveFile{room_id:room.id.clone(),message_id:message.id.clone(),path});
                                }
                            }
                        });
                    }).response.on_hover_text(format!("SHA-256: {}",file.hash));
                }
                if !message.reactions.is_empty(){ui.horizontal_wrapped(|ui|{
                    for(emoji,count)in &message.reactions{
                        if ui.small_button(format!("{}  {count}",reaction_label(emoji))).clicked(){self.send(Command::React{room_id:room.id.clone(),message_id:message.id.clone(),emoji:emoji.clone()});}
                    }
                });}
            });
        }).response;
        response.context_menu(|ui|{
            ui.small("Добавить реакцию");
            for(emoji,label)in[("+1","Нравится"),("heart","Сердце"),("smile","Улыбка")]{
                if ui.button(label).clicked(){self.send(Command::React{room_id:room.id.clone(),message_id:message.id.clone(),emoji:emoji.into()});ui.close();}
            }
            ui.separator();
            if ui.button("Скопировать текст").clicked(){ui.ctx().copy_text(message.text.clone());ui.close();}
            if own&&ui.button("Изменить").clicked(){self.edit=Some(EditDraft{room:room.id.clone(),message:message.id.clone(),text:message.text.clone(),submitted:None});ui.close();}
            if(own||owner)&&ui.button("Удалить сообщение").clicked(){self.send(Command::DeleteMessage{room_id:room.id.clone(),message_id:message.id.clone()});ui.close();}
        });
    }

    fn voice_channel(&mut self,ui:&mut egui::Ui,room:&RoomView,channel:&ChannelView)->Option<egui::Rect>{
        let p=Palette::of(ui.ctx());
        let target=(room.id.clone(),channel.id.clone());
        let own_surface=self.native_call.as_ref().is_some_and(|s|s.room==room.id&&s.channel==channel.id&&s.owner.alive.load(Ordering::Acquire));
        let own_pending=self.pending_call.as_ref().is_some_and(|s|s.room==room.id&&s.channel==channel.id);
        let another_call=self.native_call.is_some()||self.state.voice.is_some();
        let overlay=self.dialog!=Dialog::None||self.palette_open||self.edit.is_some()||self.notice.is_some()||self.members_popup||egui::Popup::is_any_open(ui.ctx());
        if !own_surface && !own_pending && !another_call && self.pending_call.is_none() &&
            !self.preload_attempted.contains(&target) && room.connection.can_call && !self.disconnected && !overlay {
            self.request_call(target.0.clone(),target.1.clone());
        }
        if own_surface {
            let rect=ui.available_rect_before_wrap();
            ui.allocate_rect(rect,egui::Sense::hover());
            ui.painter().rect_filled(rect,12,p.background);
            ui.painter().text(rect.center(),egui::Align2::CENTER_CENTER,"Открываем комнату…",FontId::proportional(15.0),p.muted);
            return Some(rect);
        }
        egui::ScrollArea::vertical().id_salt(("call_description",&room.id,&channel.id)).show(ui,|ui|{
            ui.add_space(28.0);
            let(rect,_)=ui.allocate_exact_size(Vec2::splat(62.0),egui::Sense::hover());
            ui.painter().rect_filled(rect,18,p.selected);draw_icon(ui.painter(),rect.shrink(14.0),Icon::Voice,p.accent);
            ui.add_space(18.0);ui.heading(&channel.name);ui.add_space(8.0);
            ui.add(egui::Label::new(RichText::new("Голос, камера и экран — прямо здесь, в Volna. Можно прийти первым и ждать друзей.").color(p.muted)).wrap());
            ui.add_space(18.0);
            if let Some(error)=self.call_error.as_ref(){ui.add(egui::Label::new(RichText::new(error).color(p.warning)).wrap());ui.add_space(12.0);}
            if self.pending_call.is_some() {
                ui.spinner();ui.weak("Открываем встроенную комнату…");
            } else {
                if another_call {ui.weak("Открыта другая голосовая комната. Переход завершит текущий звонок.");}
                if ui.add_enabled_ui(room.connection.can_call&&!self.disconnected,|ui|
                    action_button(ui,Icon::Call,if another_call{"Перейти в эту комнату"}else{"Открыть комнату"},true)).inner
                    .on_hover_text("Комната откроется без включения устройств. Для входа нажмите кнопку внутри неё.").clicked(){
                    self.request_call(room.id.clone(),channel.id.clone());
                }
            }
            ui.add_space(12.0);
            ui.add(egui::Label::new(RichText::new("Микрофон запрашивается только после нажатия «Войти». Камера и показ экрана включаются отдельно. Настройки → Голос: локальная проверка устройств.").size(12.0).color(p.muted)).wrap());
            if !room.connection.can_call {
                ui.add_space(18.0);ui.add(egui::Label::new(&room.connection.detail).wrap());
                if room.connection.can_retry&&action_button(ui,Icon::Retry,"Повторить подключение",false).clicked(){self.send(Command::RetryConnection{room_id:room.id.clone()});}
            }
        });
        None
    }

    fn welcome(&mut self,ui:&mut egui::Ui){
        let p=Palette::of(ui.ctx());
        egui::ScrollArea::vertical().id_salt("welcome_scroll").show(ui,|ui|{
            ui.add_space((ui.available_height()*0.13).clamp(24.0,94.0));
            let wide=ui.available_width()>800.0;
            ui.horizontal_top(|ui|{
                let width=if wide{440.0}else{ui.available_width().min(520.0)};
                ui.allocate_ui_with_layout(Vec2::new(width,390.0),Layout::top_down(Align::Min),|ui|{
                    let(rect,_)=ui.allocate_exact_size(Vec2::splat(76.0),egui::Sense::hover());draw_wave(ui.painter(),rect,p.accent);
                    ui.add_space(22.0);
                    ui.label(RichText::new("Свои люди.\nСвоя волна.").size(if wide{42.0}else{34.0}).strong());
                    ui.add_space(15.0);
                    ui.add(egui::Label::new(RichText::new("Создайте пространство для друзей или присоединитесь к разговору по приглашению.").size(15.0).color(p.muted)).wrap());
                    ui.add_space(24.0);
                    if action_button(ui,Icon::Plus,"Создать сообщество",true).clicked(){self.dialog=Dialog::Create;}
                    if action_button(ui,Icon::Invite,"У меня есть приглашение",false).clicked(){self.dialog=Dialog::Join;}
                    ui.add_space(18.0);
                    ui.label(RichText::new("Скопировать → вставить → общаться").size(12.0).color(p.muted));
                    ui.add_space(8.0);
                    if ui.link("Как подключиться с другом").clicked(){self.open_settings();self.settings_tab=1;}
                });
                if wide{
                    let size=(ui.available_width()-24.0).clamp(200.0,330.0);
                    let(rect,_)=ui.allocate_exact_size(Vec2::splat(size),egui::Sense::hover());
                    ui.painter().circle_stroke(rect.center(),size*0.44,Stroke::new(1.0,p.line));
                    ui.painter().circle_stroke(rect.center(),size*0.32,Stroke::new(1.0,p.line));
                    let tile=egui::Rect::from_center_size(rect.center(),Vec2::splat(size*0.42));
                    ui.painter().rect_filled(tile,24,p.selected);
                    draw_wave(ui.painter(),tile.shrink(16.0),p.accent);
                }
            });
        });
    }

    fn dialog(&mut self,ctx:&egui::Context,room:Option<&RoomView>){
        let p=Palette::of(ctx);
        let focus=self.focused_dialog!=self.dialog;
        if focus {
            if self.dialog!=Dialog::None&&self.focused_dialog==Dialog::None { self.dialog_return_focus=ctx.memory(|m|m.focused()); }
            if self.dialog==Dialog::None { if let Some(id)=self.dialog_return_focus.take(){ctx.memory_mut(|m|m.request_focus(id));} }
            self.focused_dialog=self.dialog;
        }
        let width=(ctx.content_rect().width()-80.0).clamp(320.0,510.0);
        let pending=self.pending_room.is_some();let mut open=true;
        match self.dialog{
            Dialog::None=>{},
            Dialog::Create=>{
                modal_panel(ctx,"create_room","Новое сообщество",width,&mut open,|ui|{
                        ui.add_space(5.0);ui.heading("Место для своих");ui.weak("Как назовём ваше пространство?");
                        ui.add_space(14.0);ui.label("Название сообщества");
                        let input=ui.add(TextEdit::singleline(&mut self.community_name).id_salt("new_room_name").hint_text("Своя компания").char_limit(80).desired_width(f32::INFINITY));
                        if focus{input.request_focus();}
                        ui.add_space(14.0);
                        if ui.add_enabled(!pending&&!self.disconnected&&!self.community_name.trim().is_empty(),
                            egui::Button::new(RichText::new("Создать сообщество").color(p.action_text)).fill(p.accent)).clicked(){
                            let submitted=self.community_name.trim().to_owned();let request_id=uuid::Uuid::new_v4().to_string();
                            if self.send(Command::CreateCommunity{name:submitted.clone(),request_id:request_id.clone()}){
                                self.room_error=None;
                                self.pending_room=Some(PendingRoom{request_id,submitted,action:RoomAction::Create,started:std::time::Instant::now()});
                            }
                        }
                        if pending{ui.small("Ожидаем результат операции. Текст останется до подтверждения.");}
                        self.form_error(ui,RoomAction::Create);
                        ui.add_space(8.0);ui.small("После создания скопируйте готовое приглашение и отправьте другу.");
                    });
            }
            Dialog::Join=>{
                modal_panel(ctx,"join_room","Вступить по приглашению",width,&mut open,|ui|{
                        ui.add_space(5.0);ui.heading("На одну волну с друзьями");ui.weak("Друг скопировал приглашение? Вставьте его сюда целиком.");
                        ui.add_space(14.0);
                        let input=egui::ScrollArea::vertical().id_salt("join_input_scroll").max_height((ctx.content_rect().height()-300.0).clamp(100.0,170.0)).show(ui,|ui|
                            ui.add(TextEdit::multiline(&mut self.invite_input).id_salt("join_ticket").hint_text("volna2:… или volna1:…")
                                .desired_rows(5).desired_width(f32::INFINITY).char_limit(16384))).inner;
                        if focus{input.request_focus();}
                        ui.add_space(8.0);ui.small("Приглашение содержит секрет доступа ко всей истории. Передавайте его только тем, кого хотите видеть в сообществе.");
                        ui.add_space(12.0);
                        if ui.add_enabled(!pending&&!self.disconnected&&!self.invite_input.trim().is_empty(),
                            egui::Button::new(RichText::new("Вступить").color(p.action_text)).fill(p.accent)).clicked(){
                            let submitted=self.invite_input.trim().to_owned();let request_id=uuid::Uuid::new_v4().to_string();
                            if self.send(Command::Join{invite:submitted.clone(),request_id:request_id.clone()}){
                                self.room_error=None;
                                self.pending_room=Some(PendingRoom{request_id,submitted,action:RoomAction::Join,started:std::time::Instant::now()});
                            }
                        }
                        if pending{ui.small("Ожидаем результат операции… Текст сохранён, повторная отправка пока недоступна.");}
                        self.form_error(ui,RoomAction::Join);
                        ui.add_space(7.0);ui.small("IP адреса не нужны. Состояние поиска участников и истории появится в канале.");
                    });
            }
            Dialog::Invite=>{
                if let Some(room)=room{
                    modal_panel(ctx,"room_invite","Пригласить друга",width,&mut open,|ui|{
                            ui.heading(&room.name);ui.weak("Скопируйте приглашение и отправьте его другу.");
                            ui.add_space(17.0);let ready=!room.invite.trim().is_empty();
                            let copied=self.invite_copied.is_some_and(|t|t.elapsed()<Duration::from_secs(3));
                            if ui.add_enabled_ui(ready,|ui|action_button(ui,if copied{Icon::Check}else{Icon::Copy},if copied{"Скопировано"}else{"Скопировать приглашение"},true)).inner.clicked(){
                                ctx.copy_text(room.invite.clone());self.invite_copied=Some(std::time::Instant::now());
                            }
                            if !ready{
                                ui.add_space(10.0);ui.label(RichText::new("Приглашение ещё готовится").color(p.muted));
                                ui.add(egui::Label::new(&room.connection.detail).wrap());
                                if room.connection.can_retry&&ui.button("Повторить подключение").clicked(){self.send(Command::RetryConnection{room_id:room.id.clone()});}
                            }else{
                                ui.collapsing("Показать полный текст",|ui|{let mut invite=room.invite.clone();egui::ScrollArea::vertical().id_salt("invite_text_scroll").max_height(180.0).show(ui,|ui|{ui.add(TextEdit::multiline(&mut invite).interactive(false).desired_rows(4).desired_width(f32::INFINITY));});});
                            }
                            ui.add_space(12.0);ui.small("Друг вставляет приглашение в Volna и открывает канал. Можно зайти в звонок первым.");
                            ui.add_space(8.0);ui.small("Все держатели приглашения имеют один групповой ключ. Отзыв доступа и смена ключа пока недоступны.");
                            ui.collapsing("Личная беседа",|ui|{ui.small("Создайте отдельное сообщество и передайте приглашение только одному собеседнику. Это частная группа, не отдельный протокол личных сообщений.");});
                        });
                }else{self.dialog=Dialog::None;}
            }
            Dialog::Channel=>{
                if let Some(room)=room{
                    modal_panel(ctx,"new_channel","Новый канал",width,&mut open,|ui|{
                            ui.heading("Ещё одна тема для разговора");ui.add_space(14.0);
                            let input=ui.add(TextEdit::singleline(&mut self.channel_name).id_salt("channel_name").hint_text("обсуждения").char_limit(40).desired_width(f32::INFINITY));
                            if focus{input.request_focus();}
                            ui.horizontal(|ui|{
                                ui.selectable_value(&mut self.channel_kind,ChannelKind::Text,"Текстовый");
                                ui.selectable_value(&mut self.channel_kind,ChannelKind::Voice,"Голосовой");
                            });ui.add_space(12.0);
                            if ui.add_enabled(room.owner==self.state.local_peer&&!self.channel_name.trim().is_empty(),
                                egui::Button::new(RichText::new("Создать канал").color(p.action_text)).fill(p.accent)).clicked()
                                &&self.send(Command::CreateChannel{room_id:room.id.clone(),name:self.channel_name.trim().into(),kind:self.channel_kind}){
                                self.channel_name.clear();self.dialog=Dialog::None;
                            }
                            ui.small("Канал виден всем участникам сообщества.");
                        });
                }else{self.dialog=Dialog::None;}
            }
            Dialog::Settings=>self.settings(ctx),
        }
        if !open{self.dialog=Dialog::None;}
    }

    fn form_error(&self,ui:&mut egui::Ui,action:RoomAction){
        let Some((kind,message))=self.room_error.as_ref().filter(|(kind,_)|*kind==action)else{return;};
        let p=Palette::of(ui.ctx());
        ui.add_space(12.0);
        Frame::new().fill(p.danger_soft).stroke(Stroke::new(1.0,p.danger)).corner_radius(10).inner_margin(12).show(ui,|ui|{
            ui.horizontal_wrapped(|ui|{
                draw_small_icon(ui,Icon::Info,p.danger);
                ui.label(RichText::new(if *kind==RoomAction::Join{"Приглашение не принято"}else{"Не удалось создать сообщество"}).color(p.danger).strong());
            });
            ui.label("Текст оставлен в форме. Проверьте его и повторите действие.");
            ui.collapsing("Причина",|ui|{ui.add(egui::Label::new(message).wrap());});
        });
    }

    fn settings(&mut self, ctx: &egui::Context) {
        let p=Palette::of(ctx);
        let mut open = true;
        modal_panel(ctx,"settings","Настройки",(ctx.content_rect().width()-80.0).clamp(320.0,670.0),&mut open,|ui|{
                ui.horizontal(|ui| {
                    ui.selectable_value(&mut self.settings_tab, 0, "Профиль");
                    ui.selectable_value(&mut self.settings_tab, 1, "Автоматическое подключение");
                    ui.selectable_value(&mut self.settings_tab, 3, "Голос");
                    ui.selectable_value(&mut self.settings_tab, 2, "Дополнительно");
                });
                ui.separator();
                egui::ScrollArea::vertical().id_salt("settings_scroll").max_height((ctx.content_rect().height()-180.0).clamp(180.0,590.0)).show(ui, |ui| {
                    if self.settings_tab == 0 {
                    ui.add_space(12.0);
                    ui.label(RichText::new("Внешний вид").size(21.0).strong());
                    ui.weak("Тема сохраняется в вашем профиле.");
                    ui.add_space(14.0);
                    ui.horizontal(|ui|{
                        let width=((ui.available_width()-12.0)/2.0).max(130.0);
                        for (theme,title,note) in [(Appearance::Signal,"Signal","Графит и мята"),(Appearance::Daylight,"Daylight","Светлая и терракота")] {
                            if theme_card(ui,theme,title,note,self.state.theme==theme,width).clicked(){self.send(Command::SetTheme{theme});}
                        }
                    });
                    ui.add_space(22.0);
                    ui.heading("Ваш профиль");
                    ui.weak("Имя видно друзьям. Ключ устройства остаётся локальным.");
                    ui.add_space(9.0);
                    ui.horizontal(|ui| {
                        ui.add(TextEdit::singleline(&mut self.nickname_input).hint_text("Имя участника").char_limit(40));
                        if ui.add_enabled(!self.nickname_input.trim().is_empty(), egui::Button::new("Сохранить имя")).clicked() {
                            self.send(Command::SetNickname { nickname: self.nickname_input.trim().to_owned() });
                        }
                    });
                    ui.add_space(15.0);
                    ui.label(RichText::new("Идентификатор устройства").strong());
                    ui.small("Peer ID — отпечаток ключа. Для важных контактов сравните его с собеседником по другому каналу.");
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(RichText::new(&self.state.local_peer).monospace().small()).wrap());
                        if ui.small_button("Копировать").clicked() { ctx.copy_text(self.state.local_peer.clone()); }
                    });
                    ui.add_space(22.0);
                    Frame::new().fill(p.surface).corner_radius(12).inner_margin(15).show(ui, |ui| {
                        ui.label(RichText::new("Приглашайте тех, кому доверяете").strong());
                        ui.small("Приглашение даёт доступ ко всей истории сообщества. Отзыв приглашений и смена группового ключа пока недоступны.");
                    });
                    } else if self.settings_tab == 1 {
                        ui.add_space(12.0);
                        ui.heading("Встретьтесь на одной волне");
                        ui.weak("Создайте сообщество → скопируйте приглашение → отправьте другу.");
                        ui.label("Друг нажимает «У меня есть приглашение», вставляет текст и открывает общий канал. Для звонка оба выберите голосовую комнату.");
                        ui.add_space(14.0);
                        Frame::new().fill(p.surface).corner_radius(12).inner_margin(16).show(ui, |ui| {
                            let (label, color) = if self.state.network.auto_enabled && self.state.network.auto_ready { ("Поиск участников готов", p.accent) }
                                else if self.state.network.auto_enabled { ("Подготавливаем автоматическое подключение…", p.accent) }
                                else { ("Автоматическое подключение выключено", p.muted) };
                            ui.horizontal(|ui|{draw_small_icon(ui,Icon::Globe,color);ui.label(RichText::new(label).strong().color(color));});
                            ui.add(egui::Label::new(&self.state.network.auto_status).wrap());
                            ui.small("Это фактическое состояние приложения. Наличие сохранённого сообщества не означает, что другие участники сейчас доступны.");
                            ui.add_space(10.0);
                            ui.small(if self.state.network.auto_mode == "public" && self.state.network.auto_enabled {
                                "Использует публичные узлы n0/Iroh для поиска и запасного маршрута. Они видят адреса устройств; сообщения остаются зашифрованными."
                            } else {
                                "При включении автоматического интернета будут использоваться публичные узлы n0/Iroh для поиска и запасного маршрута. Они будут видеть адреса устройств; сообщения остаются зашифрованными. В текущем локальном или выключенном режиме автоматическое подключение не обращается к внешней сети."
                            });
                            if ui.button(if self.state.network.auto_enabled { "Отключить" } else { "Включить автоматический интернет" }).clicked() {
                                self.send(Command::SetAutoNetwork { enabled: !self.state.network.auto_enabled });
                            }
                            ui.small("Настройка относится только к этому профилю Volna.");
                        });
                        ui.add_space(14.0);
                        ui.collapsing("Дополнительно: ручные параметры сети", |ui| {
                        ui.collapsing("Дополнительно: импорт профиля подключения", |ui| {
                        Frame::new().fill(p.surface).corner_radius(12).inner_margin(16).show(ui, |ui| {
                            ui.label(RichText::new("Параметры выбранной вами сети").strong());
                            ui.small("Можно вставить JSON профиль с адресами узлов участников и дополнительными ICE настройками. Volna проверит параметры перед применением.");
                            ui.add(TextEdit::multiline(&mut self.network_profile_input).password(!self.reveal_network_profile)
                                .desired_rows(4).desired_width(f32::INFINITY).char_limit(32768)
                                .hint_text("JSON профиль: version, relays, media_route, ice_servers, relay_only"));
                            ui.checkbox(&mut self.reveal_network_profile, "Показать профиль (может содержать данные доступа)");
                            if ui.add_enabled(!self.network_profile_input.trim().is_empty() && self.pending_network_import.is_none(), egui::Button::new(RichText::new("Применить профиль подключения").color(p.action_text)).fill(p.accent)).clicked() {
                                let text = self.network_profile_input.trim().to_owned();
                                match serde_json::from_str::<crate::network::ConnectionProfile>(&text) {
                                    Ok(profile) => {
                                        // Match the engine's canonicalisation and duplicate removal.
                                        let expected = profile.relays.iter().map(|value| crate::network::relay_base(value).map(|address| address.to_string()))
                                            .collect::<Result<BTreeSet<_>, _>>();
                                        match expected {
                                            Ok(expected) => {
                                                if self.send(Command::ImportNetwork { profile: text }) {
                                                    self.pending_network_import = Some(PendingNetworkImport {
                                                        expected_relays: expected.into_iter().collect(), before: self.relay_input.clone(),
                                                        edit_revision: self.relay_edit_revision, started: std::time::Instant::now(),
                                                    });
                                                    self.relay_input_dirty = false;
                                                    self.reveal_network_profile = false;
                                                }
                                            }
                                            Err(_) => self.notice = Some("В профиле есть неверный адрес узла. Проверьте полный multiaddr с Peer ID и попробуйте снова.".into()),
                                        }
                                    }
                                    Err(_) => self.notice = Some("Не удалось прочитать JSON профиль подключения. Проверьте формат и имена полей; содержимое и данные доступа не отправлены.".into()),
                                }
                            }
                            if self.pending_network_import.is_some() { ui.small("Проверяем применение профиля…"); }
                            ui.small("Адреса узлов сохраняются в профиле. Дополнительные ICE данные доступа живут только до закрытия приложения; при необходимости их вводят снова.");
                        });
                        });
                        ui.add_space(17.0);
                        ui.label(RichText::new("Узлы участников").size(17.0).strong());
                        ui.small("Добавьте полный адрес доступного узла с функцией ретрансляции. Узел помогает при сложном NAT, если он доступен и имеет свободный ресурс. Можно указать несколько независимых узлов.");
                        ui.add_space(6.0);
                        if ui.add(TextEdit::multiline(&mut self.relay_input).desired_rows(4).desired_width(f32::INFINITY)
                            .char_limit(16384).hint_text("По одному полному multiaddr на строку: /ip4/…/tcp/…/p2p/…")).changed() {
                            self.relay_input_dirty = true;
                            self.relay_edit_revision = self.relay_edit_revision.wrapping_add(1);
                        }
                        if ui.add_enabled(self.pending_network_import.is_none(), egui::Button::new("Сохранить узлы участников")).clicked() {
                            let relays = self.relay_input.lines().map(str::trim).filter(|line| !line.is_empty()).map(str::to_owned).collect();
                            self.send(Command::ConfigureNetwork { relays });
                        }
                        ui.horizontal_wrapped(|ui| {
                            ui.colored_label(if self.state.network.reserved_relays > 0 { p.accent } else { p.muted }, format!("Узлов с резервированием: {}", self.state.network.reserved_relays));
                            ui.small(format!("Напрямую: {} · через relay: {}", self.state.network.direct_connections, self.state.network.relayed_connections));
                        });
                        ui.add(egui::Label::new(&self.state.network.status).wrap());
                        ui.add_space(17.0);
                        ui.label(RichText::new("Голос, камера и экран через Volna").size(17.0).strong());
                        ui.small("Откройте голосовую комнату и выберите маршрут «Через сеть Volna». Зашифрованные WebRTC пакеты пройдут через P2P связи участников. Оставьте «Напрямую», если прямая связь уже работает.");
                        ui.add_space(9.0);
                        ui.small("Для сложного NAT нужен хотя бы один доступный узел. Сетевые параметры относятся только к этому профилю. Пароли, приглашения и историю сюда не публикуют.");
                        });
                    } else if self.settings_tab == 3 {
                        self.voice_settings(ui);
                    } else {
                    ui.add_space(12.0);
                    ui.heading("Что происходит с соединением");
                    ui.add(egui::Label::new(&self.state.network.status).wrap());
                    ui.add_space(14.0);
                    ui.label(RichText::new("Адреса этого устройства").strong());
                    if self.state.addresses.is_empty() { ui.weak("Адреса ещё не получены от сетевого ядра."); }
                    for address in &self.state.addresses {
                        ui.horizontal_wrapped(|ui| {
                            ui.add(egui::Label::new(RichText::new(address).monospace().small()).wrap());
                            if ui.small_button("Копировать").clicked() { ctx.copy_text(address.clone()); }
                        });
                    }
                    ui.small("В одной локальной сети Volna находит участников автоматически. Локальный IP адрес сам по себе недоступен из интернета; relay адрес появляется после успешного резервирования.");
                    ui.add_space(16.0);
                    ui.label(RichText::new("Подключиться к пиру вручную").strong());
                    ui.add(TextEdit::singleline(&mut self.address_input).hint_text("/ip4/…/tcp/…/p2p/…")
                        .char_limit(2048).desired_width(f32::INFINITY));
                    if ui.add_enabled(!self.address_input.trim().is_empty(), egui::Button::new("Подключиться")).clicked() {
                        self.send(Command::Dial { address: self.address_input.trim().to_owned() });
                    }
                    ui.add_space(16.0);
                    ui.heading(format!("Соединения · {}", self.state.connected_peers.len()));
                    for peer in &self.state.connected_peers {
                        ui.add(egui::Label::new(RichText::new(peer).monospace().small()).wrap());
                    }
                    if self.state.connected_peers.is_empty() { ui.weak("Активных P2P соединений пока нет."); }
                    ui.separator();
                    ui.small("Голос, камера и экран работают во встроенной комнате. Отзыв приглашений и ротация групповых ключей ещё не реализованы.");
                    }
                });
            });
        if !open { self.dialog = Dialog::None; }
    }

    fn voice_settings(&mut self,ui:&mut egui::Ui) {
        let p=Palette::of(ui.ctx());
        ui.add_space(12.0);ui.heading("Проверьте звук до звонка");
        ui.add(egui::Label::new("Проверка локальная. Запись не сохраняется и не отправляется. Устройства включаются только кнопками ниже.").wrap());
        ui.add_space(14.0);
        ui.horizontal_wrapped(|ui|{
            if ui.add_enabled(!self.audio_view.mic_running,egui::Button::new("Микрофон · 10 секунд")).clicked(){
                if let Err(error)=self.audio_check.start_microphone(){self.local_test_status=Some(format!("Микрофон: {error}"));}
            }
            if ui.add_enabled(!self.audio_view.tone_running,egui::Button::new("Тестовый звук · 2 секунды")).clicked(){
                if let Err(error)=self.audio_check.start_tone(){self.local_test_status=Some(format!("Звук: {error}"));}
            }
            if ui.add_enabled(self.audio_view.mic_running||self.audio_view.tone_running,egui::Button::new("Остановить")).clicked(){self.audio_check.stop();}
        });
        self.audio_view=self.audio_check.poll();
        ui.add_space(12.0);
        ui.add(egui::Label::new(&self.audio_view.status).wrap());
        if let Some(name)=&self.audio_view.input_name{ui.small(format!("Вход: {name}"));}
        if let Some(name)=&self.audio_view.output_name{ui.small(format!("Выход: {name}"));}
        ui.add_space(8.0);
        let level=(self.audio_view.rms*6.0).clamp(0.0,1.0);
        ui.add(egui::ProgressBar::new(level).fill(p.accent).text(format!("Уровень микрофона · {:.0}%",self.audio_view.rms*100.0)));
        ui.small(format!("Пик {:.0}% · максимальный {:.0}%",self.audio_view.peak*100.0,self.audio_view.maximum_peak*100.0));
        if self.audio_view.mic_running{ui.small(format!("До остановки микрофона: {:.1} с",self.audio_view.mic_remaining_ms as f32/1000.0));}
        if self.audio_view.tone_running{ui.small(format!("До остановки звука: {:.1} с",self.audio_view.tone_remaining_ms as f32/1000.0));}
        if let Some(error)=&self.audio_view.mic_error{ui.add(egui::Label::new(RichText::new(error).color(p.warning)).wrap());}
        if let Some(error)=&self.audio_view.tone_error{ui.add(egui::Label::new(RichText::new(error).color(p.warning)).wrap());}
        ui.small("Тест использует устройства Windows по умолчанию. Слышен ли звук, определяете вы. В комнате можно выбрать конкретный микрофон.");
        ui.add_space(22.0);ui.separator();ui.add_space(10.0);
        ui.heading("Проверить разговор локально");
        ui.add(egui::Label::new("Откроются два новых окна с отдельными тестовыми профилями и общим голосовым каналом. Интернет и захват устройств автоматически не включаются. В каждом окне нажмите «Войти» самостоятельно.").wrap());
        if ui.add_enabled(!self.local_test.is_running(),egui::Button::new("Два тестовых окна")).clicked(){
            self.audio_check.stop();
            match self.local_test.start(){
                Ok(())=>self.local_test_status=Some("Подготавливаем два изолированных профиля…".into()),
                Err(error)=>self.local_test_status=Some(format!("Не удалось открыть тестовые окна: {error}")),
            }
        }
        if self.local_test.is_running(){ui.spinner();}
        if let Some(status)=&self.local_test_status{ui.add(egui::Label::new(status).wrap());}
        ui.small("Тестовые окна самостоятельные: закройте их после проверки. Основной профиль и его сообщества не меняются.");
    }

    fn edit_dialog(&mut self,ctx:&egui::Context){
        let Some(mut draft)=self.edit.take()else{return;};let p=Palette::of(ctx);let mut open=true;
        modal_panel(ctx,"edit_message","Изменить сообщение",(ctx.content_rect().width()-80.0).clamp(320.0,500.0),&mut open,|ui|{
                egui::ScrollArea::vertical().id_salt("edit_text_scroll").max_height((ctx.content_rect().height()-220.0).clamp(100.0,240.0)).show(ui,|ui|{ui.add(TextEdit::multiline(&mut draft.text).id_salt("edit_text").desired_rows(5).desired_width(f32::INFINITY).char_limit(4000));});
                if ui.add_enabled(draft.submitted.is_none()&&!draft.text.trim().is_empty(),
                    egui::Button::new(RichText::new("Сохранить изменение").color(p.action_text)).fill(p.accent)).clicked()
                    &&self.send(Command::EditMessage{room_id:draft.room.clone(),message_id:draft.message.clone(),text:draft.text.clone()}){
                    draft.submitted=Some((draft.text.clone(),std::time::Instant::now()));
                }
                if draft.submitted.is_some(){ui.small("Ждём подтверждения сохранения. Текст остаётся в редакторе.");}
            });
        if open{self.edit=Some(draft);}
    }

    fn command_palette(&mut self,ctx:&egui::Context){
        if !self.palette_open{return;}let p=Palette::of(ctx);
        let mut action=None;let mut open=true;
        modal_panel(ctx,"quick_switch","Быстрый переход",(ctx.content_rect().width()-80.0).clamp(320.0,530.0),&mut open,|ui|{
                let r=ui.add(TextEdit::singleline(&mut self.palette_query).id_salt("palette_query").hint_text("Канал, сообщество или действие…").char_limit(128).desired_width(f32::INFINITY));
                if self.palette_focus{r.request_focus();self.palette_focus=false;}
                // Filter after TextEdit consumed this frame's text events.
                if r.changed(){self.palette_index=0;}
                let query=self.palette_query.trim().to_lowercase();
                let mut items=Vec::new();
                for room in &self.state.rooms{for channel in &room.channels{
                    let title=format!("{} {}",if channel.kind==ChannelKind::Text{"#"}else{"Голос ·"},channel.name);
                    if query.is_empty()||format!("{} {}",room.name,title).to_lowercase().contains(&query){
                        items.push(NavItem{title,subtitle:room.name.clone(),action:NavAction::Channel(room.id.clone(),channel.id.clone())});
                    }
                }}
                for(title,item_action)in[("Создать сообщество",NavAction::Create),("Вступить по приглашению",NavAction::Join),("Настройки",NavAction::Settings)]{
                    if query.is_empty()||title.to_lowercase().contains(&query){items.push(NavItem{title:title.into(),subtitle:"Действие".into(),action:item_action});}
                }
                let down=ctx.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::ArrowDown));
                let up=ctx.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::ArrowUp));
                let enter=!self.ime.blocks_submit()&&ctx.input_mut(|i|i.consume_key(egui::Modifiers::NONE,egui::Key::Enter));
                if !items.is_empty(){
                    self.palette_index=self.palette_index.min(items.len()-1);
                    if down{self.palette_index=(self.palette_index+1).min(items.len()-1);}
                    if up{self.palette_index=self.palette_index.saturating_sub(1);}
                    if enter{action=Some(items[self.palette_index].action.clone());}
                }
                ui.add_space(10.0);
                if items.is_empty(){ui.weak("Совпадений нет. Попробуйте другое название.");}
                egui::ScrollArea::vertical().id_salt("palette_results").max_height((ctx.content_rect().height()-230.0).clamp(150.0,380.0)).show(ui,|ui|{
                    for(index,item)in items.iter().enumerate(){
                        let selected=index==self.palette_index;
                        let response=ui.add_sized([ui.available_width(),44.0],egui::Button::new(
                            RichText::new(format!("{}    ·    {}",item.title,item.subtitle)).size(14.0))
                            .fill(if selected{p.selected}else{Color32::TRANSPARENT}).stroke(Stroke::NONE).corner_radius(7));
                        if response.clicked(){action=Some(item.action.clone());}
                        if selected&&(down||up){response.scroll_to_me(Some(Align::Center));}
                    }
                });ui.separator();ui.small("↑ ↓ — выбрать · Enter — открыть · Esc — закрыть");
            });
        if !open{self.palette_open=false;}
        if let Some(action)=action{
            self.palette_open=false;
            match action{
                NavAction::Channel(room,channel)=>self.navigate(room,channel),
                NavAction::Create=>self.dialog=Dialog::Create,
                NavAction::Join=>self.dialog=Dialog::Join,
                NavAction::Settings=>self.open_settings(),
            }
        }
    }

    fn notice(&mut self, ctx: &egui::Context) {
        if let Some(message) = self.notice.clone() {
            let mut open = true;
            modal_panel(ctx,"notice","Сообщение приложения",(ctx.content_rect().width()-80.0).clamp(320.0,490.0),&mut open,|ui|{
                    ui.add(egui::Label::new(message).wrap());
                    if ui.button("Понятно").clicked() { self.notice = None; }
                });
            if !open { self.notice = None; }
        }
    }
}

impl eframe::App for VolnaApp {
    fn update(&mut self,ctx:&egui::Context,frame:&mut eframe::Frame){
        self.receive();
        self.poll_native_call();
        self.audio_view=self.audio_check.poll();
        if let Some(result)=self.local_test.poll(){self.local_test_status=Some(match result{Ok(message)=>message,Err(message)=>format!("Тестовые окна: {message}")});}
        ctx.input(|i|self.ime.observe(&i.events));
        if self.applied_theme!=Some(self.state.theme){configure_theme(ctx,self.state.theme);self.applied_theme=Some(self.state.theme);}
        self.shortcuts(ctx);
        self.rendered_frames=self.rendered_frames.saturating_add(1);
        if self.screenshot.is_some()&&self.rendered_frames>=30&&!self.state.local_peer.is_empty()&&!self.screenshot_requested{
            self.screenshot_requested=true;ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
        }
        if self.screenshot_requested{
            let captured=ctx.input(|i|i.events.iter().find_map(|e|if let egui::Event::Screenshot{image,..}=e{Some(image.clone())}else{None}));
            if let(Some(image),Some(path))=(captured,self.screenshot.as_ref()){
                let bytes:Vec<u8>=image.pixels.iter().flat_map(|p|p.to_array()).collect();
                if let Err(error)=image::save_buffer(path,&bytes,image.size[0]as u32,image.size[1]as u32,image::ColorType::Rgba8){eprintln!("UI capture failed: {error}");}
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        let p=Palette::of(ctx);
        self.community_rail(ctx);
        let sidebar_room=self.room().map(|r|RoomView{id:r.id.clone(),name:r.name.clone(),owner:r.owner.clone(),
            channels:r.channels.clone(),members:Vec::new(),messages:BTreeMap::new(),invite:r.invite.clone(),connection:r.connection.clone()});
        self.channel_sidebar(ctx,sidebar_room.as_ref());
        // Navigation above is applied before selecting the displayed message window.
        let room=self.room().map(|r|{
            let messages=self.selected_channel.as_ref().and_then(|id|r.messages.get(id).map(|m|(id.clone(),m.clone()))).into_iter().collect();
            RoomView{id:r.id.clone(),name:r.name.clone(),owner:r.owner.clone(),channels:r.channels.clone(),members:r.members.clone(),
                messages,invite:r.invite.clone(),connection:r.connection.clone()}
        });
        if let Some(room)=room.as_ref(){self.member_panel(ctx,room);}
        let channel=room.as_ref().and_then(|r|r.channels.iter().find(|c|self.selected_channel.as_deref()==Some(c.id.as_str()))).cloned();
        self.channel_header(ctx,room.as_ref(),channel.as_ref());
        if let Some(room)=room.as_ref(){self.connection_strip(ctx,room);}
        if let(Some(room),Some(channel))=(room.as_ref(),channel.as_ref()){self.composer(ctx,room,channel);}
        let mut call_bounds=None;
        egui::CentralPanel::default().frame(Frame::new().fill(p.background).inner_margin(egui::Margin::symmetric(22,8))).show(ctx,|ui|{
            match(room.as_ref(),channel.as_ref()){
                (Some(room),Some(channel))if channel.kind==ChannelKind::Voice=>{call_bounds=self.voice_channel(ui,room,channel);},
                (Some(room),Some(channel))=>self.messages(ui,room,channel),
                (Some(room),None)=>{
                    ui.add_space(40.0);ui.heading("Пока нет каналов");
                    if room.owner==self.state.local_peer{
                        ui.weak("Создайте первый текстовый или голосовой канал.");
                        if ui.button("Создать канал").clicked(){self.dialog=Dialog::Channel;}
                    }else{ui.weak("Владелец ещё не создал каналы. Список обновится из истории сообщества.");}
                }
                _=>self.welcome(ui),
            }
        });
        self.dialog(ctx,room.as_ref());self.edit_dialog(ctx);self.command_palette(ctx);self.notice(ctx);
        if self.dialog!=Dialog::Settings||self.settings_tab!=3 {
            if self.audio_view.mic_running||self.audio_view.tone_running{self.audio_check.stop();self.audio_view=self.audio_check.poll();}
        }
        let overlay=self.dialog!=Dialog::None||self.edit.is_some()||self.palette_open||self.notice.is_some()||self.members_popup||egui::Popup::is_any_open(ctx);
        self.sync_native_call(ctx,frame,if overlay{None}else{call_bounds});
        ctx.request_repaint_after(Duration::from_millis(100));
    }
}

impl Drop for VolnaApp {
    fn drop(&mut self) { self.audio_check.stop();self.pending_call=None;self.native_call=None;self.handle.shutdown(); }
}

fn initials(text: &str) -> String {
    let text = text.trim();
    if text.is_empty() { return "?".into(); }
    text.chars().take(2).flat_map(char::to_uppercase).collect()
}

fn connection_label(phase: &str, p: Palette) -> (&'static str, Color32) {
    match phase {
        "preparing" => ("Подготавливаем подключение…", p.accent),
        "waiting" => ("Ждём участников", p.muted),
        "connecting" => ("Соединяемся…", p.accent),
        "syncing" => ("Загружаем историю…", p.accent),
        "ready" => ("Связь готова", p.accent),
        "offline" => ("Сейчас нет связи с участниками", p.muted),
        "stale" => ("Нужно новое приглашение", p.warning),
        _ => ("Проверяем подключение…", p.muted),
    }
}

fn avatar(ui:&mut egui::Ui,name:&str,color:Color32,size:f32)->egui::Rect{
    let(rect,_)=ui.allocate_exact_size(Vec2::splat(size),egui::Sense::hover());
    ui.painter().rect_filled(rect,(size*0.3).round() as u8,Palette::of(ui.ctx()).selected);
    ui.painter().text(rect.center(),egui::Align2::CENTER_CENTER,initials(name),FontId::proportional(size*0.39),color);
    rect
}
fn compact(text:&str,max:usize)->String{
    let mut chars=text.chars();let prefix:String=chars.by_ref().take(max).collect();
    if chars.next().is_some(){format!("{prefix}…")}else{prefix}
}
fn identity_color(id:&str,ctx:&egui::Context)->Color32{
    let dark=ctx.style().visuals.dark_mode;
    let values=if dark{[[141,228,200],[154,189,233],[232,188,140],[203,189,222]]}else{[[45,107,88],[56,91,139],[149,78,43],[113,79,130]]};
    let index=id.bytes().fold(0usize,|n,b|n.wrapping_add(b as usize))%values.len();
    let c=values[index];Color32::from_rgb(c[0],c[1],c[2])
}
fn status_dot(ui:&mut egui::Ui,color:Color32){
    let(rect,_)=ui.allocate_exact_size(Vec2::new(9.0,12.0),egui::Sense::hover());
    ui.painter().circle_filled(rect.center(),2.5,color);
}
fn badge(ui:&egui::Ui,center:egui::Pos2,count:usize){
    let p=Palette::of(ui.ctx());ui.painter().circle_filled(center,9.0,p.accent);
    ui.painter().text(center,egui::Align2::CENTER_CENTER,if count>99{"99+".into()}else{count.to_string()},FontId::proportional(9.0),p.action_text);
}
fn draw_small_icon(ui:&mut egui::Ui,icon:Icon,color:Color32){
    let(rect,_)=ui.allocate_exact_size(Vec2::splat(20.0),egui::Sense::hover());draw_icon(ui.painter(),rect,icon,color);
}
fn icon_button(ui:&mut egui::Ui,icon:Icon,label:&str,selected:bool)->egui::Response{
    let p=Palette::of(ui.ctx());let(rect,r)=ui.allocate_exact_size(Vec2::splat(36.0),egui::Sense::click());
    let danger=matches!(icon,Icon::Hangup);
    if selected||r.hovered(){ui.painter().rect_filled(rect,8,if danger{p.danger_soft}else if selected{p.selected}else{p.hover});}
    draw_icon(ui.painter(),rect.shrink(8.0),icon,if danger{p.danger}else if selected{p.accent}else{p.muted});
    if r.has_focus(){ui.painter().rect_stroke(rect,8,Stroke::new(2.0,p.focus),egui::StrokeKind::Inside);}
    r.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::Button,ui.is_enabled(),selected,label));
    r.on_hover_text(label)
}
fn action_button(ui:&mut egui::Ui,icon:Icon,label:&str,primary:bool)->egui::Response{
    let p=Palette::of(ui.ctx());let danger=matches!(icon,Icon::Hangup);
    let color=if !ui.is_enabled(){p.muted}else if primary{p.action_text}else if danger{p.danger}else{p.text};
    let text=ui.painter().layout_no_wrap(label.to_owned(),FontId::proportional(14.0),color);
    let width=(text.size().x+60.0).min(ui.available_width().max(40.0));
    let(rect,r)=ui.allocate_exact_size(Vec2::new(width,40.0),egui::Sense::click());
    let fill=if primary&&ui.is_enabled(){p.accent}else if danger{p.danger_soft}else if r.hovered(){p.hover}else{p.sidebar};
    ui.painter().rect_filled(rect,8,fill);
    ui.painter().rect_stroke(rect,8,Stroke::new(1.0,if primary&&ui.is_enabled(){p.accent}else if danger{p.danger}else{p.control}),egui::StrokeKind::Inside);
    draw_icon(ui.painter(),egui::Rect::from_center_size(egui::pos2(rect.left()+22.0,rect.center().y),Vec2::splat(20.0)),icon,color);
    let clip=egui::Rect::from_min_max(egui::pos2(rect.left()+40.0,rect.top()),rect.right_bottom());
    ui.painter().with_clip_rect(clip).galley(egui::pos2(rect.left()+40.0,rect.center().y-text.size().y/2.0),text,color);
    if r.has_focus(){ui.painter().rect_stroke(rect.expand(2.0),10,Stroke::new(2.0,p.focus),egui::StrokeKind::Inside);}
    r.widget_info(||egui::WidgetInfo::labeled(egui::WidgetType::Button,ui.is_enabled(),label));
    r
}
fn nav_row(ui:&mut egui::Ui,name:&str,icon:Icon,selected:bool,count:usize)->egui::Response{
    let p=Palette::of(ui.ctx());let(rect,r)=ui.allocate_exact_size(Vec2::new(ui.available_width(),39.0),egui::Sense::click());
    if selected||r.hovered(){ui.painter().rect_filled(rect,8,if selected{p.selected}else{p.hover});}
    draw_icon(ui.painter(),egui::Rect::from_center_size(egui::pos2(rect.left()+19.0,rect.center().y),Vec2::splat(20.0)),icon,if selected{p.accent}else{p.muted});
    let text_rect=egui::Rect::from_min_max(egui::pos2(rect.left()+38.0,rect.top()),egui::pos2(rect.right()-if count>0{28.0}else{8.0},rect.bottom()));
    ui.painter().with_clip_rect(text_rect).text(egui::pos2(text_rect.left(),rect.center().y),egui::Align2::LEFT_CENTER,name,FontId::proportional(14.0),if selected{p.accent}else{p.muted});
    if count>0{badge(ui,egui::pos2(rect.right()-13.0,rect.center().y),count);}
    if r.has_focus(){ui.painter().rect_stroke(rect,8,Stroke::new(2.0,p.focus),egui::StrokeKind::Inside);}
    r.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::Button,ui.is_enabled(),selected,name));
    r.on_hover_text(if count>0{format!("{name}\nНовые сообщения этого сеанса: {count}. Это локальная отметка, не удалённое прочтение.")}else{name.to_owned()})
}
fn date_divider(ui:&mut egui::Ui,title:&str){
    let p=Palette::of(ui.ctx());let(rect,_)=ui.allocate_exact_size(Vec2::new(ui.available_width(),24.0),egui::Sense::hover());
    let font=FontId::proportional(11.0);let text=ui.painter().layout_no_wrap(title.to_owned(),font,p.muted);
    let middle=egui::Rect::from_center_size(rect.center(),text.size()+Vec2::new(24.0,0.0));
    for(left,right)in[(rect.left(),middle.left()),(middle.right(),rect.right())]{
        if right>left{ui.painter().line_segment([egui::pos2(left,rect.center().y),egui::pos2(right,rect.center().y)],Stroke::new(1.0,p.line));}
    }
    ui.painter().galley(rect.center()-text.size()/2.0,text,p.muted);
}
fn theme_card(ui:&mut egui::Ui,theme:Appearance,title:&str,note:&str,selected:bool,width:f32)->egui::Response{
    let p=Palette::of(ui.ctx());let preview=Palette::new(theme);
    let(rect,r)=ui.allocate_exact_size(Vec2::new(width,142.0),egui::Sense::click());
    ui.painter().rect_filled(rect,12,p.sidebar);
    ui.painter().rect_stroke(rect,12,Stroke::new(if selected{2.0}else{1.0},if selected{p.accent}else{p.line}),egui::StrokeKind::Inside);
    let stage=egui::Rect::from_min_max(rect.min+Vec2::splat(10.0),egui::pos2(rect.right()-10.0,rect.top()+80.0));
    ui.painter().rect_filled(stage,6,preview.background);
    let side=egui::Rect::from_min_size(stage.min+Vec2::splat(7.0),Vec2::new(stage.width()*0.22,stage.height()-14.0));
    ui.painter().rect_filled(side,4,preview.surface);
    let start=side.right()+8.0;
    for(index,fraction)in[(0,0.72),(1,0.9),(2,0.54)].into_iter(){
        let line=egui::Rect::from_min_size(egui::pos2(start,stage.top()+15.0+index as f32*14.0),Vec2::new((stage.right()-start-9.0)*fraction,5.0));
        ui.painter().rect_filled(line,2,if index==0{preview.accent}else{preview.line});
    }
    draw_icon(ui.painter(),egui::Rect::from_min_size(egui::pos2(rect.left()+12.0,rect.top()+94.0),Vec2::splat(18.0)),if theme==Appearance::Signal{Icon::Moon}else{Icon::Sun},p.muted);
    ui.painter().text(egui::pos2(rect.left()+38.0,rect.top()+102.0),egui::Align2::LEFT_CENTER,title,FontId::proportional(14.0),p.text);
    ui.painter().text(egui::pos2(rect.left()+12.0,rect.top()+125.0),egui::Align2::LEFT_CENTER,note,FontId::proportional(11.0),p.muted);
    if selected{draw_icon(ui.painter(),egui::Rect::from_min_size(egui::pos2(rect.right()-28.0,rect.top()+93.0),Vec2::splat(18.0)),Icon::Check,p.accent);}
    if r.has_focus(){ui.painter().rect_stroke(rect.expand(2.0),14,Stroke::new(2.0,p.focus),egui::StrokeKind::Inside);}
    r.widget_info(||egui::WidgetInfo::selected(egui::WidgetType::Button,ui.is_enabled(),selected,format!("{title}. {note}")));
    r
}
fn modal_panel(ctx:&egui::Context,id:&str,title:&str,width:f32,open:&mut bool,content:impl FnOnce(&mut egui::Ui)){
    let p=Palette::of(ctx);
    let response=egui::Modal::new(egui::Id::new(id))
        .frame(Frame::new().fill(p.sidebar).stroke(Stroke::new(1.0,p.control)).corner_radius(20).inner_margin(24))
        .show(ctx,|ui|{
            ui.set_width(width);
            ui.horizontal(|ui|{
                ui.add_sized([(ui.available_width()-44.0).max(80.0),28.0],egui::Label::new(RichText::new(title).size(12.0).color(p.muted)));
                if icon_button(ui,Icon::Close,"Закрыть · Esc",false).clicked(){*open=false;}
            });
            ui.add_space(10.0);
            egui::ScrollArea::vertical().id_salt(("modal_body",id)).max_height((ctx.content_rect().height()-190.0).max(200.0)).show(ui,content);
        });
    if response.should_close(){*open=false;}
}
fn connection_hint(phase:&str)->&'static str{
    match phase {
        "preparing"=>"Готовим приглашение и поиск участников.",
        "waiting"=>"Пригласите друга или зайдите в голосовую комнату первым.",
        "connecting"=>"Ищем доступный путь к участникам.",
        "syncing"=>"Загружаем доступную историю.",
        "ready"=>"Можно продолжать разговор.",
        "offline"=>"Отправленные сообщения сохраняются локально.",
        "stale"=>"Попросите у друга новое приглашение.",
        _=>"Состояние уточняется.",
    }
}
#[derive(Default)]
struct CompositionGuard { active:bool, event_this_frame:bool }
impl CompositionGuard {
    fn observe(&mut self,events:&[egui::Event]){
        self.event_this_frame=false;
        for event in events {
            if let egui::Event::Ime(event)=event {
                self.event_this_frame=true;
                match event {
                    egui::ImeEvent::Enabled|egui::ImeEvent::Preedit(_)=>self.active=true,
                    egui::ImeEvent::Commit(_)|egui::ImeEvent::Disabled=>self.active=false,
                }
            }
        }
    }
    fn blocks_submit(&self)->bool{self.active||self.event_this_frame}
}
fn short_time(ms:u64)->String{let s=ms/1000;format!("{:02}:{:02}",s/3600%24,s/60%60)}
fn utc_date(ms:u64)->String{
    let z=(ms/86_400_000)as i64+719468;
    let era=z/146097;let doe=z-era*146097;
    let yoe=(doe-doe/1460+doe/36524-doe/146096)/365;
    let mut year=yoe+era*400;let doy=doe-(365*yoe+yoe/4-yoe/100);let mp=(5*doy+2)/153;
    let day=doy-(153*mp+2)/5+1;let month=mp+if mp<10{3}else{-9};year+=if month<=2{1}else{0};
    format!("{day:02}.{month:02}.{year} · UTC")
}

fn format_time(timestamp_ms: u64) -> String {
    let seconds = timestamp_ms / 1000;
    format!("{:02}:{:02} UTC", seconds / 3600 % 24, seconds / 60 % 60)
}

fn format_size(bytes: usize) -> String {
    if bytes >= 1024 * 1024 { format!("{:.1} МиБ", bytes as f64 / (1024.0 * 1024.0)) }
    else if bytes >= 1024 { format!("{:.1} КиБ", bytes as f64 / 1024.0) }
    else { format!("{bytes} Б") }
}

fn reaction_label(emoji: &str) -> &str {
    match emoji {
        "+1" => "Нравится",
        "heart" => "Сердце",
        "smile" => "Улыбка",
        other => other,
    }
}

fn safe_file_hint(name: &str) -> String {
    let sanitized: String = name.chars().filter(|ch| !ch.is_control() && !matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .take(120).collect();
    let sanitized = sanitized.trim_matches([' ', '.']);
    if sanitized.is_empty() { "attachment.bin".to_owned() } else { sanitized.to_owned() }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::contracts::{ConnectionView, RoomOpenFailure, RoomOpenResult};
    use std::sync::mpsc::{SyncSender, sync_channel};

    fn room(id:&str)->RoomView {
        RoomView {
            id:id.into(), name:id.into(), owner:"local".into(),
            channels:vec![ChannelView{id:format!("{id}-chat"),name:"чат".into(),kind:ChannelKind::Text}],
            members:vec![],messages:BTreeMap::new(),invite:"fixture-ticket".into(),
            connection:ConnectionView{phase:"waiting".into(),detail:"fixture".into(),can_call:true,can_retry:false},
        }
    }

    fn snapshot()->ViewState {
        ViewState {
            local_peer:"local".into(),nickname:"Тест".into(),
            rooms:vec![room("current"),room("known")],..ViewState::default()
        }
    }

    fn app()->(VolnaApp,SyncSender<UiEvent>,tokio::sync::mpsc::Receiver<Command>) {
        let(command_tx,command_rx)=tokio::sync::mpsc::channel(8);
        let(event_tx,event_rx)=sync_channel(8);
        let mut app=VolnaApp::new(EngineHandle{commands:command_tx,events:event_rx,worker:None},std::env::temp_dir(),false);
        event_tx.send(UiEvent::Snapshot(snapshot())).unwrap();app.receive();
        (app,event_tx,command_rx)
    }

    fn submit_join(app:&mut VolnaApp,request_id:&str,invite:&str) {
        app.dialog=Dialog::Join;app.invite_input=invite.into();
        assert!(app.send(Command::Join{invite:invite.into(),request_id:request_id.into()}));
        app.pending_room=Some(PendingRoom{
            request_id:request_id.into(),submitted:invite.into(),action:RoomAction::Join,started:std::time::Instant::now(),
        });
    }


    fn native_owner()->NativeHostLease {
        NativeHostLease{client_id:uuid::Uuid::new_v4(),alive:std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true))}
    }

    fn call_event(request_id:uuid::Uuid,owner:NativeHostLease)->UiEvent {
        UiEvent::OpenCall{request_id,room_id:"current".into(),channel_id:"voice".into(),url:"http://127.0.0.1:1/#token=fixture".into(),owner}
    }

    #[test]
    fn revoked_open_event_cannot_replace_current_surface_or_leave_it() {
        let(mut app,events,mut commands)=app();
        while commands.try_recv().is_ok(){}
        let request_id=uuid::Uuid::new_v4();
        app.pending_call=Some(PendingCall{request_id,room:"current".into(),channel:"voice".into(),started:std::time::Instant::now()});
        let current=native_owner();let current_id=current.client_id;
        events.send(call_event(request_id,current)).unwrap();app.receive();
        let stale=native_owner();stale.revoke();
        events.send(call_event(request_id,stale)).unwrap();app.receive();
        assert_eq!(app.native_call.as_ref().map(|s|s.owner.client_id),Some(current_id));
        assert!(commands.try_recv().is_err(),"A stale owner must not send Leave for its successor");
    }

    #[test]
    fn native_leave_revokes_queued_owner_and_cannot_resurrect() {
        let(mut app,events,mut commands)=app();
        while commands.try_recv().is_ok(){}
        let request_id=uuid::Uuid::new_v4();
        app.pending_call=Some(PendingCall{request_id,room:"current".into(),channel:"voice".into(),started:std::time::Instant::now()});
        let owner=native_owner();let queued=owner.clone();
        events.send(call_event(request_id,owner)).unwrap();app.receive();
        app.leave_native_call();
        assert!(!queued.alive.load(Ordering::Acquire));
        assert!(matches!(commands.try_recv(),Ok(Command::LeaveVoice)));
        events.send(call_event(request_id,queued)).unwrap();app.receive();
        assert!(app.native_call.is_none());
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn return_to_existing_room_preserves_lease_and_does_not_open_again() {
        let(mut app,events,mut commands)=app();
        while commands.try_recv().is_ok(){}
        let request_id=uuid::Uuid::new_v4();
        app.pending_call=Some(PendingCall{request_id,room:"current".into(),channel:"voice".into(),started:std::time::Instant::now()});
        let owner=native_owner();let alive=owner.alive.clone();
        events.send(call_event(request_id,owner)).unwrap();app.receive();
        app.navigate("known".into(),"known-chat".into());
        app.request_call("current".into(),"voice".into());
        assert_eq!(app.selected_channel.as_deref(),Some("voice"));
        assert!(alive.load(Ordering::Acquire));
        assert!(commands.try_recv().is_err(),"Returning must not reset an existing room");
    }

    #[test]
    fn late_open_for_timed_out_same_channel_cannot_consume_retry() {
        let(mut app,events,mut commands)=app();
        while commands.try_recv().is_ok(){}
        app.request_call("current".into(),"voice".into());
        let first=match commands.try_recv().unwrap(){Command::OpenCall{request_id,..}=>request_id,_=>panic!("expected first OpenCall")};
        app.pending_call.as_mut().unwrap().started=std::time::Instant::now()-Duration::from_secs(16);
        app.receive();
        assert!(app.pending_call.is_none(),"first request timed out without cancelling core work");
        app.request_call("current".into(),"voice".into());
        let second=match commands.try_recv().unwrap(){Command::OpenCall{request_id,..}=>request_id,_=>panic!("expected retry OpenCall")};
        assert_ne!(first,second);
        let old_owner=native_owner();let old_alive=old_owner.alive.clone();
        events.send(call_event(first,old_owner)).unwrap();app.receive();
        assert!(!old_alive.load(Ordering::Acquire),"late first owner must be revoked");
        assert_eq!(app.pending_call.as_ref().map(|p|p.request_id),Some(second));
        assert!(app.native_call.is_none(),"late first response must not install a surface");
        assert!(commands.try_recv().is_err(),"rejecting old event must not leave the retry");
        let new_owner=native_owner();let new_id=new_owner.client_id;let new_alive=new_owner.alive.clone();
        events.send(call_event(second,new_owner)).unwrap();app.receive();
        assert!(app.pending_call.is_none());
        assert_eq!(app.native_call.as_ref().map(|s|s.owner.client_id),Some(new_id));
        assert!(new_alive.load(Ordering::Acquire));
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn ime_commit_enter_is_not_a_message_submit() {
        let mut guard=CompositionGuard::default();
        guard.observe(&[egui::Event::Ime(egui::ImeEvent::Enabled),egui::Event::Ime(egui::ImeEvent::Preedit("текст".into()))]);
        assert!(guard.blocks_submit());
        guard.observe(&[]);
        assert!(guard.blocks_submit());
        guard.observe(&[egui::Event::Ime(egui::ImeEvent::Commit("текст".into()))]);
        assert!(guard.blocks_submit(),"Enter in the commit frame belongs to the IME");
        guard.observe(&[]);
        assert!(!guard.blocks_submit(),"A later deliberate Enter can send");
        guard.observe(&[egui::Event::Ime(egui::ImeEvent::Disabled)]);
        assert!(guard.blocks_submit(),"Do not use the same event frame for submission");
        guard.observe(&[]);
        assert!(!guard.blocks_submit());
    }

    #[test]
    fn transport_notice_before_success_keeps_request_and_selects_known_room() {
        let(mut app,events,_commands)=app();
        submit_join(&mut app,"join-known","submitted-ticket");
        events.send(UiEvent::Notice("Не удалось подключиться к одному адресу".into())).unwrap();
        app.receive();
        assert_eq!(app.pending_room.as_ref().map(|p|p.request_id.as_str()),Some("join-known"));
        assert_eq!(app.invite_input,"submitted-ticket");
        let mut state=snapshot();
        state.room_opened=Some(RoomOpenResult{request_id:"join-known".into(),room_id:"known".into()});
        events.send(UiEvent::Snapshot(state)).unwrap();app.receive();
        assert!(app.pending_room.is_none());
        assert_eq!(app.selected_room.as_deref(),Some("known"));
        assert_eq!(app.selected_channel.as_deref(),Some("known-chat"));
        assert!(app.invite_input.is_empty());
        assert!(app.dialog==Dialog::None);
    }

    #[test]
    fn stale_failure_cannot_release_a_new_join_request() {
        let(mut app,events,_commands)=app();
        submit_join(&mut app,"new-request","new-ticket");
        let mut state=snapshot();
        state.room_open_failed=Some(RoomOpenFailure{request_id:"expired-request".into(),message:"Старая ошибка".into()});
        events.send(UiEvent::Snapshot(state)).unwrap();app.receive();
        assert_eq!(app.pending_room.as_ref().map(|p|p.request_id.as_str()),Some("new-request"));
        assert_eq!(app.invite_input,"new-ticket");
        assert!(app.notice.is_none());
        assert!(app.dialog==Dialog::Join);
    }

    #[test]
    fn matching_failure_preserves_an_invite_edited_after_submission() {
        let(mut app,events,_commands)=app();
        submit_join(&mut app,"bad-request","old-ticket");
        app.invite_input="corrected-ticket".into();
        let mut state=snapshot();
        state.room_open_failed=Some(RoomOpenFailure{request_id:"bad-request".into(),message:"Неверное приглашение".into()});
        events.send(UiEvent::Snapshot(state)).unwrap();app.receive();
        assert!(app.pending_room.is_none());
        assert_eq!(app.invite_input,"corrected-ticket");
        assert!(app.notice.is_none());
        assert_eq!(app.room_error.as_ref().map(|(action,message)|(*action,message.as_str())),Some((RoomAction::Join,"Неверное приглашение")));
        assert!(app.dialog==Dialog::Join);
    }
}

