//! Offline, per-user alpha installer. No recursive deletion, downloads, process
//! killing, elevation, services, file associations or automatic updates.
use anyhow::{Context, Result, bail, ensure};
use eframe::egui;
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::{self, File, OpenOptions}, io::{Read, Write}, os::windows::{ffi::OsStrExt, fs::{MetadataExt, OpenOptionsExt}}, path::{Component, Path, PathBuf}, process::Command};
use windows::{core::{Interface, PCWSTR}, Win32::{Foundation::CloseHandle, Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH}, System::{Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED}, Registry::*, Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE}}, UI::Shell::{SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, ShellLink}}};

const PRODUCT: &str = "Sarkozy0707.Volna.Alpha";
const VERSION: &str = env!("CARGO_PKG_VERSION");
const STATE: &str = "install-state.json";
const REG_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Sarkozy0707.Volna.Alpha";
const MAX_FILE: u64 = 512 * 1024 * 1024;
const ALLOWED: &[&str] = &["volna.exe", "volna-setup.exe", "WebView2Loader.dll", "libgcc_s_seh-1.dll", "libstdc++-6.dll", "libwinpthread-1.dll", "README.md", "LICENSE", "THIRD_PARTY.md", "THIRD_PARTY_NOTICES.txt", "THIRD_PARTY_COMPONENTS.json", "THIRD_PARTY_SOURCES.zip", "INSTALL.md", "FRIEND-TEST.md", "SHA256SUMS.txt"];

pub struct PayloadFile { pub name: &'static str, pub sha256: &'static str, pub bytes: &'static [u8] }
include!(concat!(env!("OUT_DIR"), "/setup_payload.rs"));

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedFile { name: String, sha256: String }
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OwnedVersion { id: String, files: Vec<OwnedFile> }
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Shortcut { desktop: bool, sha256: String }
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallState { product: String, schema: u32, active: String, previous: Option<String>, versions: Vec<OwnedVersion>, shortcuts: Vec<Shortcut> }

fn manager_version(state: &InstallState) -> Result<&OwnedVersion> {
    // Installation appends new owned versions. Keep the newest capable manager
    // for launch/uninstall even when rollback selects an older application.
    // An old manager may not recognize newly introduced payload filenames.
    state.versions.last().context("Нет менеджера установленной программы")
}

fn wide(value: impl AsRef<std::ffi::OsStr>) -> Vec<u16> { value.as_ref().encode_wide().chain(Some(0)).collect() }
fn hash(bytes: &[u8]) -> String { hex::encode(Sha256::digest(bytes)) }
fn valid_hash(value: &str) -> bool { value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()) }
fn valid_id(id: &str) -> bool { !id.is_empty() && id.len() <= 100 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.') && id != "." && id != ".." }
fn valid_name(name: &str) -> bool { ALLOWED.contains(&name) }
fn check_state(state: &InstallState) -> Result<()> {
    ensure!(state.product == PRODUCT && state.schema == 1, "Неизвестный формат установки");
    ensure!(state.versions.len() <= 16 && !state.versions.is_empty(), "Превышен лимит сохранённых версий (16)");
    let mut ids = std::collections::BTreeSet::new();
    for version in &state.versions {
        ensure!(valid_id(&version.id) && ids.insert(&version.id), "Некорректная версия в манифесте");
        ensure!(version.files.len() <= ALLOWED.len(), "Слишком много файлов");
        let mut names = std::collections::BTreeSet::new();
        for file in &version.files { ensure!(valid_name(&file.name) && valid_hash(&file.sha256) && names.insert(&file.name), "Недопустимый файл в манифесте"); }
        ensure!(version.files.iter().any(|f| f.name == "volna.exe") && version.files.iter().any(|f| f.name == "volna-setup.exe"), "Неполная версия");
    }
    ensure!(ids.contains(&state.active), "Активная версия не найдена");
    if let Some(previous) = &state.previous { ensure!(ids.contains(previous), "Предыдущая версия не найдена"); }
    ensure!(state.shortcuts.len() <= 2 && state.shortcuts.iter().all(|s| valid_hash(&s.sha256)), "Недопустимые ярлыки");
    Ok(())
}

/// Reject every existing reparse point, not just the leaf. This is a fail-closed
/// same-user filesystem policy; it is not protection from a malicious account
/// replacing an ancestor concurrently after the check.
fn check_path(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Ожидается абсолютный путь");
    let mut prefix = PathBuf::new();
    for part in path.components() {
        ensure!(!matches!(part, Component::ParentDir | Component::CurDir), "Небезопасный путь");
        prefix.push(part.as_os_str());
        match fs::symlink_metadata(&prefix) {
            Ok(meta) => ensure!(meta.file_attributes() & 0x400 == 0, "Путь содержит ссылку/reparse point: {}", prefix.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error).context("Не удалось проверить путь"),
        }
    }
    Ok(())
}
fn known_folder(id: &windows::core::GUID) -> Result<PathBuf> {
    let ptr = unsafe { SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)? };
    let value = unsafe { ptr.to_string() };
    unsafe { CoTaskMemFree(Some(ptr.0.cast())); }
    let result = PathBuf::from(value?); check_path(&result)?; Ok(result)
}
#[derive(Clone)]
struct Target { root: PathBuf, test: bool }
impl Target {
    fn new(test: Option<PathBuf>) -> Result<Self> {
        let result = if let Some(root) = test {
            // Test mode is an explicit isolated directory, never a profile or an
            // arbitrary existing folder. It disables registry and shortcuts.
            let leaf = root.file_name().and_then(|v| v.to_str()).unwrap_or_default();
            let suffix = leaf.strip_prefix("Volna-Installer-Test-").context("Тестовый каталог должен называться Volna-Installer-Test-<UUID>")?;
            uuid::Uuid::parse_str(suffix).context("Тестовый каталог требует UUID")?;
            Self { root, test: true }
        } else { Self { root: known_folder(&FOLDERID_LocalAppData)?.join("Programs").join("Volna"), test: false } };
        check_path(&result.root)?; Ok(result)
    }
    fn state(&self) -> Result<Option<InstallState>> {
        check_path(&self.root)?;
        let path = self.root.join(STATE); check_path(&path)?;
        if !path.exists() { return Ok(None); }
        ensure!(fs::metadata(&path)?.len() <= 128 * 1024, "Манифест слишком велик");
        let state: InstallState = serde_json::from_slice(&fs::read(path)?)?; check_state(&state)?; Ok(Some(state))
    }
    fn lock(&self) -> Result<File> {
        check_path(&self.root)?;
        if self.root.exists() && self.state()?.is_none() {
            ensure!(fs::read_dir(&self.root)?.next().is_none(), "Каталог занят чужими файлами; установка остановлена");
        }
        fs::create_dir_all(&self.root)?; check_path(&self.root)?;
        let lock_path = self.root.join(".volna-install.lock"); check_path(&lock_path)?;
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(lock_path)?;
        lock.try_lock_exclusive().context("Другая установка уже работает")?; Ok(lock)
    }
    fn file(&self, version: &str, name: &str) -> Result<PathBuf> {
        ensure!(valid_id(version) && valid_name(name), "Недопустимый путь файла");
        let path = self.root.join("versions").join(version).join(name); check_path(&path)?; Ok(path)
    }
    fn save(&self, state: &InstallState) -> Result<()> {
        check_state(state)?;
        let temporary = self.root.join(format!(".state-{}.tmp", uuid::Uuid::new_v4()));
        check_path(&temporary)?;
        let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
        file.write_all(&serde_json::to_vec_pretty(state)?)?; file.sync_all()?; drop(file);
        let path = self.root.join(STATE); check_path(&path)?;
        unsafe { MoveFileExW(PCWSTR(wide(&temporary).as_ptr()), PCWSTR(wide(&path).as_ptr()), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)?; }
        Ok(())
    }
    fn verify_version(&self, version: &OwnedVersion) -> Result<()> {
        for file in &version.files { ensure!(hash_file(&self.file(&version.id, &file.name)?)? == file.sha256, "Файл изменён: {}", file.name); }
        Ok(())
    }
    fn manager_path(&self, state: &InstallState) -> Result<PathBuf> {
        let manager = manager_version(state)?;
        let owned = manager.files.iter().find(|f| f.name == "volna-setup.exe").context("Нет менеджера версии")?;
        let path = self.file(&manager.id, &owned.name)?;
        // Rollback must work when the newest application's payload is damaged.
        // The helper has system-only imports and is verified independently;
        // rollback/launch separately verify the complete active application.
        ensure!(hash_file(&path)? == owned.sha256, "Менеджер установки изменён");
        Ok(path)
    }
    fn ensure_closed(&self, state: &InstallState) -> Result<()> {
        // Windows image sections deny a write open for a running application.
        // No process enumeration or forced termination, and no profile access.
        for version in &state.versions {
            let path = self.file(&version.id, "volna.exe")?;
            if path.exists() { OpenOptions::new().write(true).share_mode(0).open(path).context("Закройте Volna перед изменением установки")?; }
        }
        Ok(())
    }
    fn install(&self, start_menu: bool, desktop: bool) -> Result<String> {
        ensure!(!PAYLOAD.is_empty() && valid_id(PAYLOAD_ID), "Этот EXE собран без установочного payload. Скачайте Volna-Setup из Releases.");
        ensure!(PAYLOAD.len() < ALLOWED.len(), "Слишком много файлов в payload");
        let _lock = self.lock()?;
        let old = self.state()?;
        if let Some(state) = &old { self.ensure_closed(state)?; }
        let current = std::env::current_exe()?; check_path(&current)?;
        let self_bytes = read_bounded(&current)?;
        // Installer-only fixes must produce a distinct installed version too.
        let id = format!("{VERSION}-{}-{}", PAYLOAD_ID, &hash(&self_bytes)[..16]);
        ensure!(valid_id(&id), "Некорректный ID payload");
        let mut state = old.unwrap_or(InstallState { product: PRODUCT.into(), schema: 1, active: id.clone(), previous: None, versions: vec![], shortcuts: vec![] });
        if !state.versions.iter().any(|v| v.id == id) {
            ensure!(state.versions.len() < 16, "Сохранено 16 версий. Удалите установку с сохранением данных и установите заново.");
            let version_dir = self.root.join("versions").join(&id); check_path(&version_dir)?;
            ensure!(!version_dir.exists(), "Осталась незавершённая версия: {}. Установка не перезаписывает её.", version_dir.display());
            fs::create_dir_all(&version_dir)?; check_path(&version_dir)?;
            let mut files = vec![]; let mut names = std::collections::BTreeSet::new();
            for entry in PAYLOAD {
                ensure!(valid_name(entry.name) && entry.name != "volna-setup.exe" && names.insert(entry.name), "Недопустимый payload");
                ensure!(entry.bytes.len() as u64 <= MAX_FILE && hash(entry.bytes) == entry.sha256, "Повреждён payload: {}", entry.name);
                let path = self.file(&id, entry.name)?;
                write_new(&path, entry.bytes)?;
                files.push(OwnedFile { name: entry.name.into(), sha256: entry.sha256.into() });
            }
            write_new(&self.file(&id, "volna-setup.exe")?, &self_bytes)?;
            files.push(OwnedFile { name: "volna-setup.exe".into(), sha256: hash(&self_bytes) });
            let version = OwnedVersion { id: id.clone(), files }; self.verify_version(&version)?;
            state.versions.push(version);
        } else { self.verify_version(state.versions.iter().find(|v| v.id == id).context("version")?)?; }
        if state.active != id { state.previous = Some(state.active.clone()); state.active = id; }
        // Commit first. Optional OS integrations may fail, but cannot activate a
        // partially written version. Report their error without hiding install.
        self.save(&state)?;
        if !self.test {
            if let Err(error) = self.integrate(&mut state, start_menu, desktop) {
                return Ok(format!("Volna установлена. Создание ярлыков/записи удаления не завершено: {error:#}. Приложение можно открыть здесь; повтор установки повторит настройку."));
            }
            self.save(&state)?;
        }
        Ok(format!("Volna {VERSION} установлена. Данные профиля сохранены."))
    }
    fn integrate(&self, state: &mut InstallState, start_menu: bool, desktop: bool) -> Result<()> {
        let helper = self.manager_path(state)?;
        let exe = self.file(&state.active, "volna.exe")?;
        for (is_desktop, enabled) in [(false, start_menu), (true, desktop)] {
            if enabled {
                let link = shortcut_path(is_desktop)?;
                if link.exists() {
                    let owned = state.shortcuts.iter().find(|s| s.desktop == is_desktop);
                    ensure!(owned.is_some_and(|s| hash_file(&link).ok().as_deref() == Some(&s.sha256)), "Чужой/изменённый ярлык уже существует: {}", link.display());
                }
                create_shortcut(&link, &helper, &exe)?;
                state.shortcuts.retain(|s| s.desktop != is_desktop);
                state.shortcuts.push(Shortcut { desktop: is_desktop, sha256: hash_file(&link)? });
                // Record each newly-owned link before another optional operation.
                self.save(state)?;
            } else if let Some(owned) = state.shortcuts.iter().find(|s| s.desktop == is_desktop).cloned() {
                // Only an already-owned shortcut needs resolving when disabled.
                // A never-selected/redirected Desktop is never accessed.
                let path = shortcut_path(is_desktop)?;
                if path.exists() {
                    ensure!(hash_file(&path)? == owned.sha256, "Изменённый ярлык сохранён: {}", path.display());
                    check_path(&path)?; fs::remove_file(path)?;
                }
                state.shortcuts.retain(|s| s.desktop != is_desktop);
                self.save(state)?;
            }
        }
        let version = state.active.split('-').next().context("Версия установки")?;
        register(&self.root, &helper, version)?; Ok(())
    }
    fn launch(&self) -> Result<()> {
        ensure!(!self.test, "Запуск приложения из test-root запрещён: используйте отдельный явный тестовый профиль");
        let state = self.state()?.context("Volna ещё не установлена")?;
        let version = state.versions.iter().find(|v| v.id == state.active).context("Активная версия")?;
        self.verify_version(version)?;
        let exe = self.file(&state.active, "volna.exe")?;
        Command::new(&exe).current_dir(exe.parent().context("app directory")?).spawn().context("Не удалось открыть Volna")?; Ok(())
    }
    fn rollback(&self) -> Result<String> {
        let _lock = self.lock()?; let mut state = self.state()?.context("Нет установки")?; self.ensure_closed(&state)?;
        let previous = state.previous.clone().context("Предыдущая версия отсутствует")?;
        self.verify_version(state.versions.iter().find(|v| v.id == previous).context("Предыдущая версия")?)?;
        state.previous = Some(state.active.clone()); state.active = previous;
        self.save(&state)?;
        if !self.test { let start = state.shortcuts.iter().any(|s| !s.desktop); let desktop = state.shortcuts.iter().any(|s| s.desktop); self.integrate(&mut state, start, desktop)?; self.save(&state)?; }
        Ok("Предыдущая версия активирована. Профиль не изменён установщиком.".into())
    }
    fn uninstall(&self) -> Result<String> {
        let lock = self.lock()?; let state = self.state()?.context("Нет установки")?; self.ensure_closed(&state)?;
        let mut preserved = 0;
        if !self.test {
            for shortcut in &state.shortcuts { let path = shortcut_path(shortcut.desktop)?; if path.exists() { if hash_file(&path)? == shortcut.sha256 { check_path(&path)?; fs::remove_file(path)?; } else { preserved += 1; } } }
            unregister()?;
        }
        for version in &state.versions {
            for file in &version.files {
                let path = self.file(&version.id, &file.name)?;
                if path.exists() { if hash_file(&path)? == file.sha256 { check_path(&path)?; fs::remove_file(path).context("Закройте Volna и повторите удаление")?; } else { preserved += 1; } }
            }
            let dir = self.root.join("versions").join(&version.id); check_path(&dir)?; let _ = fs::remove_dir(dir); // empty only
        }
        let path = self.root.join(STATE); check_path(&path)?; fs::remove_file(path)?;
        let versions = self.root.join("versions"); check_path(&versions)?; let _ = fs::remove_dir(versions);
        drop(lock);
        let lock_path = self.root.join(".volna-install.lock"); check_path(&lock_path)?; let _ = fs::remove_file(lock_path);
        let _ = fs::remove_dir(&self.root); // never recursive
        Ok(format!("Volna удалена. Профиль и история сохранены. Изменённых/чужих файлов оставлено: {preserved}."))
    }
}

fn read_bounded(path: &Path) -> Result<Vec<u8>> { check_path(path)?; let file = File::open(path)?; ensure!(file.metadata()?.len() <= MAX_FILE, "Файл слишком велик"); let mut bytes = vec![]; file.take(MAX_FILE + 1).read_to_end(&mut bytes)?; ensure!(bytes.len() as u64 <= MAX_FILE, "Файл слишком велик"); Ok(bytes) }
fn hash_file(path: &Path) -> Result<String> { Ok(hash(&read_bounded(path)?)) }
fn write_new(path: &Path, bytes: &[u8]) -> Result<()> { check_path(path)?; let mut file = OpenOptions::new().write(true).create_new(true).open(path)?; file.write_all(bytes)?; file.sync_all()?; Ok(()) }
fn shortcut_path(desktop: bool) -> Result<PathBuf> { let folder = known_folder(if desktop { &FOLDERID_Desktop } else { &FOLDERID_Programs })?; let path = folder.join("Volna.lnk"); check_path(&path)?; Ok(path) }
fn create_shortcut(path: &Path, helper: &Path, icon: &Path) -> Result<()> {
    check_path(path)?;
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED); initialized.ok()?;
        struct Com; impl Drop for Com { fn drop(&mut self) { unsafe { CoUninitialize(); } } } let _com = Com;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(PCWSTR(wide(helper).as_ptr()))?;
        link.SetArguments(windows::core::w!("--launch"))?;
        link.SetWorkingDirectory(PCWSTR(wide(helper.parent().context("helper directory")?).as_ptr()))?;
        link.SetDescription(windows::core::w!("Volna — P2P общение"))?;
        link.SetIconLocation(PCWSTR(wide(icon).as_ptr()), 0)?;
        let persist: IPersistFile = link.cast()?;
        persist.Save(PCWSTR(wide(path).as_ptr()), true)?;
    }
    Ok(())
}
fn register(root: &Path, helper: &Path, active_version: &str) -> Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(wide(REG_KEY).as_ptr()), None, PCWSTR::null(), REG_OPTION_NON_VOLATILE, KEY_WRITE, None, &mut key, None).ok()?;
        struct Key(HKEY); impl Drop for Key { fn drop(&mut self) { let _ = unsafe { RegCloseKey(self.0) }; } } let key = Key(key);
        for (name, value) in [("DisplayName", "Volna".into()), ("DisplayVersion", active_version.into()), ("Publisher", "Sarkozy0707".into()), ("InstallLocation", root.display().to_string()), ("DisplayIcon", helper.display().to_string()), ("UninstallString", format!("\"{}\" --uninstall", helper.display())), ("URLInfoAbout", "https://github.com/Sarkozy0707/volna".into())] {
            let data: Vec<u8> = wide(value).into_iter().flat_map(u16::to_le_bytes).collect();
            RegSetValueExW(key.0, PCWSTR(wide(name).as_ptr()), None, REG_SZ, Some(&data)).ok()?;
        }
        for name in ["NoModify", "NoRepair"] { RegSetValueExW(key.0, PCWSTR(wide(name).as_ptr()), None, REG_DWORD, Some(&1u32.to_le_bytes())).ok()?; }
    }
    Ok(())
}
fn unregister() -> Result<()> { unsafe { let status = RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(wide(REG_KEY).as_ptr())); if status.0 != 2 { status.ok()?; } } Ok(()) }

/// The running installed helper cannot unlink itself. Copy to a fresh temp
/// directory, wait only for this process handle, then delete exact owned files.
/// The temp worker is intentionally left behind; no shell/self-delete trick.
fn uninstall_worker(target: &Target) -> Result<()> {
    let directory = std::env::temp_dir().join(format!("Volna-Uninstall-{}", uuid::Uuid::new_v4())); check_path(&directory)?;
    fs::create_dir(&directory)?;
    let worker = directory.join("volna-uninstall.exe"); write_new(&worker, &read_bounded(&std::env::current_exe()?)?)?;
    let mut command = Command::new(worker); command.arg("--uninstall-worker").arg("--parent").arg(std::process::id().to_string());
    if target.test { command.arg("--test-root").arg(&target.root); }
    command.spawn().context("Не удалось запустить удаление")?; Ok(())
}

pub fn run() -> Result<()> {
    let mut action = "gui"; let mut test = None; let mut parent = None; let mut no_shortcuts = false;
    let mut args = std::env::args_os().skip(1);
    while let Some(argument) = args.next() {
        match argument.to_str().context("Неверный аргумент")? {
            "--install" => action = "install", "--launch" => action = "launch", "--uninstall" => action = "uninstall", "--rollback" => action = "rollback", "--uninstall-worker" => action = "worker",
            "--test-root" => test = Some(PathBuf::from(args.next().context("Нет тестового пути")?)),
            "--parent" => parent = Some(args.next().context("Нет PID")?.to_str().context("PID")?.parse::<u32>()?),
            "--no-shortcuts" => no_shortcuts = true,
            _ => bail!("Неизвестный аргумент"),
        }
    }
    let target = Target::new(test)?;
    match action {
        "launch" => target.launch(),
        "install" => { println!("{}", target.install(!no_shortcuts, false)?); Ok(()) },
        "rollback" => { println!("{}", target.rollback()?); Ok(()) },
        "worker" => {
            let parent = parent.context("Не указан исходный процесс")?;
            match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, parent) } {
                Ok(handle) => {
                    let wait = unsafe { WaitForSingleObject(handle, 30_000) }; unsafe { CloseHandle(handle)?; }
                    ensure!(wait.0 == 0, "Исходный установщик ещё открыт");
                },
                // Parent may exit before the worker starts. Other failures
                // (including access denied) must not be interpreted as exit.
                Err(error) if error.code() == windows::core::HRESULT::from_win32(87) => {},
                Err(error) => return Err(error.into()),
            }
            let message = target.uninstall()?;
            if target.test { println!("{message}"); } else { rfd::MessageDialog::new().set_title("Volna — удаление").set_description(message).show(); }
            Ok(())
        },
        "uninstall" if target.test => { println!("{}", target.uninstall()?); Ok(()) },
        "uninstall" => {
            let answer = rfd::MessageDialog::new().set_title("Удалить Volna?").set_description("Приложение и его ярлыки будут удалены. Профиль, ключи и история останутся на компьютере. Закройте Volna перед продолжением.").set_buttons(rfd::MessageButtons::OkCancel).show();
            if answer == rfd::MessageDialogResult::Ok { uninstall_worker(&target)?; } Ok(())
        },
        _ => {
            let icon = image::load_from_memory(include_bytes!("../assets/volna.png"))?.into_rgba8();
            let size = icon.dimensions();
            let icon = egui::IconData { rgba: icon.into_raw(), width: size.0, height: size.1 };
            let options = eframe::NativeOptions { viewport: egui::ViewportBuilder::default().with_inner_size([570.0, 445.0]).with_icon(icon).with_resizable(false), ..Default::default() };
            eframe::run_native("Volna — установка", options, Box::new(move |_| Ok(Box::new(SetupUi { target, start_menu: true, desktop: false, message: None, installed: false })))).map_err(|e| anyhow::anyhow!("{e}"))
        }
    }
}
struct SetupUi { target: Target, start_menu: bool, desktop: bool, message: Option<String>, installed: bool }
impl eframe::App for SetupUi {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        ctx.set_visuals(egui::Visuals::dark());
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(16.0); ui.heading(format!("Volna {VERSION}")); ui.label("P2P общение для Windows · предварительная версия"); ui.add_space(16.0);
            ui.label("Установка только для текущего пользователя, без прав администратора.");
            ui.label("1. Установите   2. Создайте сообщество   3. Пригласите друга");
            ui.add_space(10.0); ui.small(format!("Каталог: {}", self.target.root.display()));
            ui.small("Профиль и история хранятся отдельно и сохраняются при удалении.");
            ui.add_space(10.0); ui.checkbox(&mut self.start_menu, "Ярлык в меню «Пуск»"); ui.checkbox(&mut self.desktop, "Ярлык на рабочем столе");
            ui.small("Звонки встроены в Volna; нужен Microsoft WebView2 Runtime. Микрофон и камера — по вашему действию.");
            ui.small("Alpha не подписана. Автообновления и автозапуска нет."); ui.add_space(14.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!self.installed, egui::Button::new("Установить / обновить")).clicked() {
                    match self.target.install(self.start_menu, self.desktop) { Ok(message) => { self.message = Some(message); self.installed = true; }, Err(error) => self.message = Some(format!("Установка остановлена: {error:#}")) }
                }
                if ui.add_enabled(self.installed || self.target.state().ok().flatten().is_some(), egui::Button::new("Открыть Volna")).clicked() { if let Err(error) = self.target.launch() { self.message = Some(format!("{error:#}")); } }
            });
            if let Some(message) = &self.message { ui.add_space(10.0); ui.label(message); }
            ui.add_space(8.0); ui.small("Перед обновлением закройте Volna. Для отката сделайте резервную копию профиля; совместимость будущих схем истории не гарантируется.");
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state() -> InstallState { InstallState { product: PRODUCT.into(), schema: 1, active: "0.5.0-abcdef".into(), previous: None, versions: vec![OwnedVersion { id: "0.5.0-abcdef".into(), files: vec![OwnedFile { name: "volna.exe".into(), sha256: "a".repeat(64) }, OwnedFile { name: "volna-setup.exe".into(), sha256: "b".repeat(64) }] }], shortcuts: vec![] } }
    #[test] fn manifest_rejects_traversal_and_unknown_owned_files() { let mut s = state(); assert!(check_state(&s).is_ok()); s.versions[0].files[0].name = "..\\profile\\identity.key".into(); assert!(check_state(&s).is_err()); s = state(); s.versions[0].id = "..".into(); assert!(check_state(&s).is_err()); }
    #[test] fn manifest_requires_existing_active_version_and_unique_files() { let mut s = state(); s.active = "0.4.0-other".into(); assert!(check_state(&s).is_err()); s = state(); let duplicate = s.versions[0].files[0].clone(); s.versions[0].files.push(duplicate); assert!(check_state(&s).is_err()); }
    #[test] fn payload_verification_detects_alteration() { let original = hash(b"owned payload"); assert_ne!(original, hash(b"changed payload")); assert!(valid_hash(&original)); assert!(!valid_name("profile.json")); }
    #[test] fn test_root_launch_fails_before_profile_or_process_access() {
        let root = std::env::temp_dir().join(format!("Volna-Installer-Test-{}", uuid::Uuid::new_v4()));
        let target = Target::new(Some(root.clone())).unwrap();
        assert!(target.launch().unwrap_err().to_string().contains("test-root"));
        assert!(!root.exists());
    }
    #[test] fn rollback_keeps_new_manager_for_payload_names_unknown_to_old_versions() {
        let mut s=state();let mut newer=s.versions[0].clone();newer.id="0.6.0-new".into();
        newer.files.push(OwnedFile {name:"WebView2Loader.dll".into(),sha256:"c".repeat(64)});
        s.versions.push(newer);s.previous=Some("0.6.0-new".into());
        assert!(check_state(&s).is_ok());assert_eq!(s.active,"0.5.0-abcdef");
        assert_eq!(manager_version(&s).unwrap().id,"0.6.0-new");
        assert_ne!(manager_version(&s).unwrap().id,s.active);
        s.active="0.6.0-new".into();assert_eq!(manager_version(&s).unwrap().id,"0.6.0-new");
    }
    #[test] fn rollback_manager_accepts_damaged_inactive_app_but_rejects_damaged_helper() {
        let root = std::env::temp_dir().join(format!("Volna-Installer-Test-{}", uuid::Uuid::new_v4()));
        let target = Target::new(Some(root.clone())).unwrap();
        let version_dir = root.join("versions").join("0.6.0-new");
        fs::create_dir_all(&version_dir).unwrap();
        let helper = version_dir.join("volna-setup.exe");
        let app = version_dir.join("volna.exe");
        fs::write(&helper, b"owned manager").unwrap();
        fs::write(&app, b"damaged inactive application").unwrap();
        let mut s = state();
        s.versions.push(OwnedVersion { id: "0.6.0-new".into(), files: vec![
            OwnedFile { name: "volna-setup.exe".into(), sha256: hash(b"owned manager") },
            OwnedFile { name: "volna.exe".into(), sha256: hash(b"original application") },
        ] });
        assert!(target.verify_version(s.versions.last().unwrap()).is_err());
        assert_eq!(target.manager_path(&s).unwrap(), helper);
        fs::write(&helper, b"altered manager").unwrap();
        assert!(target.manager_path(&s).is_err());
        fs::remove_file(helper).unwrap(); fs::remove_file(app).unwrap();
        fs::remove_dir(&version_dir).unwrap(); fs::remove_dir(root.join("versions")).unwrap(); fs::remove_dir(root).unwrap();
    }
}
