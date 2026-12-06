//! Windows-only embedded call surface. Own this on the eframe UI/STA thread.
//! The caller owns room/session state, engine Leave, and native host liveness.
//! Hiding is not Leave; Drop closes the native WebView, not the engine session.
//! No browser launch, Runtime installer, permission auto-grant, or timer flags.

use anyhow::{Context, Result, ensure};
use std::{fs, os::windows::fs::MetadataExt, path::{Component, Path, PathBuf}, sync::{Arc, atomic::{AtomicBool, Ordering}}};
use webview2_com::{ProcessFailedEventHandler, WebResourceRequestedEventHandler, take_pwstr};
use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
use windows::{core::{PWSTR, w}, Win32::{Foundation::ERROR_FILE_NOT_FOUND, System::{Com::IStream, Registry::{RegGetValueW, RegOpenKeyExW, RegCloseKey, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY, KEY_WOW64_64KEY, RRF_RT_REG_SZ}}}};
use wry::{WebContext, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
    PermissionKind, PermissionResponse, NewWindowResponse, Rect, raw_window_handle::HasWindowHandle};

const MAX_URL_BYTES: usize = 8192;

/// No Debug: URLs passed to this module carry the in-memory bridge bearer.
#[derive(Clone)]
struct LocalOrigin { root: String }

impl LocalOrigin {
    fn from_call_url(url: &str) -> Result<Self> {
        ensure!(url.len() <= MAX_URL_BYTES && !url.bytes().any(|b| b <= b' ' || b == 127), "Неверный локальный адрес звонка");
        let (base, fragment) = url.split_once('#').context("В адресе звонка нет локального токена")?;
        ensure!(fragment.starts_with("token=") && fragment.len() > 6 && !fragment.contains('#'), "Неверный локальный токен звонка");
        let port = base.strip_prefix("http://127.0.0.1:").and_then(|v| v.strip_suffix('/')).context("Звонок должен использовать собственный loopback адрес")?;
        let parsed: u16 = port.parse().context("Неверный порт звонка")?;
        ensure!(parsed != 0 && parsed.to_string() == port, "Неверный порт звонка");
        Ok(Self { root: base.to_owned() })
    }

    fn navigation_allowed(&self, url: &str) -> bool {
        url.len() <= MAX_URL_BYTES && url.split('#').next() == Some(self.root.as_str())
    }

    fn resource_allowed(&self, url: &str) -> bool {
        if url.len() > MAX_URL_BYTES { return false; }
        // A trailing slash makes the authority boundary exact; foreign ports,
        // userinfo and 127.0.0.1.evil cannot match. Blob/data media is local data,
        // not an external network fetch; the served CSP still applies.
        url.starts_with(&self.root)
            || url.starts_with(&format!("blob:{}", self.root))
            || url.starts_with("data:image/")
    }
}

pub struct EmbeddedCall {
    // Drop the view before the context. Wry closes its controller/child HWND.
    webview: Option<WebView>,
    _context: WebContext,
    resource_token: i64,
    failure_token: i64,
    owner_alive: Arc<AtomicBool>,
    failed: Arc<AtomicBool>,
}

struct CreationGuard { alive: Arc<AtomicBool>, armed: bool }
impl Drop for CreationGuard {
    fn drop(&mut self) { if self.armed { self.alive.store(false, Ordering::Release); } }
}

impl EmbeddedCall {
    pub fn new(parent: &impl HasWindowHandle, url: &str, profile_dir: PathBuf, bounds: Rect, owner_alive: Arc<AtomicBool>) -> Result<Self> {
        // Same Arc as the bridge's bound NativeHostLease. On any failure during
        // construction the owner cannot accidentally keep capture authorized.
        let mut creation = CreationGuard { alive: owner_alive.clone(), armed: true };
        ensure!(owner_alive.load(Ordering::Acquire), "Владелец медиапанели уже закрыт");
        ensure_no_profile_override()?;
        let origin = LocalOrigin::from_call_url(url)?;
        ensure!(runtime_registered(), "Для встроенного звонка нужен Microsoft WebView2 Runtime. Текст и локальная проверка микрофона доступны без него. Автоматическая установка не выполняется.");
        check_profile_path(&profile_dir)?;
        fs::create_dir_all(&profile_dir).context("Не удалось создать отдельный профиль медиапанели")?;
        check_profile_path(&profile_dir)?;
        let mut context = WebContext::new(Some(profile_dir));
        let navigation = origin.clone();
        // Start blank. Install the native resource filter before loading any
        // application document. No borrowed parent handle escapes this call.
        let webview = WebViewBuilder::new_with_web_context(&mut context)
            .with_bounds(bounds)
            .with_visible(false)
            .with_focused(false)
            .with_devtools(false)
            .with_clipboard(false)
            .with_general_autofill_enabled(false)
            .with_browser_accelerator_keys(false)
            .with_default_context_menus(false)
            .with_browser_extensions_enabled(false)
            // Wry's default arguments disable msSmartScreenProtection. An
            // explicit empty override keeps that protection/default policies.
            // Microsoft's browser flags are development-only, not liveness.
            .with_additional_browser_args("")
            .with_navigation_handler(move |candidate| navigation.navigation_allowed(&candidate))
            .with_new_window_req_handler(|_, _| NewWindowResponse::Deny)
            .with_download_started_handler(|_, _| false)
            .with_permission_handler(|kind| match kind {
                PermissionKind::Microphone | PermissionKind::Camera => PermissionResponse::Default,
                // Screen capture is the native picker/getDisplayMedia path on
                // Windows, not an automatically allowed generic permission.
                _ => PermissionResponse::Deny,
            })
            .build_as_child(parent)
            .context("Не удалось создать встроенную медиапанель WebView2")?;

        let core = webview.webview();
        let environment = webview.environment();
        let mut resource_token = 0;
        let mut failure_token = 0;
        let failed = Arc::new(AtomicBool::new(false));
        unsafe {
            let callback_alive = owner_alive.clone();
            let callback_failed = failed.clone();
            core.add_ProcessFailed(
                &ProcessFailedEventHandler::create(Box::new(move |_, _| {
                    // Fail closed immediately on the COM callback thread. No
                    // COM destructor or engine/HTTP wait occurs in this callback.
                    callback_alive.store(false, Ordering::Release);
                    callback_failed.store(true, Ordering::Release);
                    Ok(())
                })),
                &mut failure_token,
            )?;
            let forbidden = environment.CreateWebResourceResponse(
                None::<&IStream>, 403, w!("Forbidden"),
                w!("Content-Length: 0\r\nCache-Control: no-store\r\nContent-Type: text/plain\r\n"),
            ).context("Не удалось создать ограничение ресурсов медиапанели")?;
            core.add_WebResourceRequested(
                &WebResourceRequestedEventHandler::create(Box::new(move |sender, args| {
                    let Some(args) = args else { return Ok(()); };
                    // CoTaskMem-owned strings must be freed even on an API
                    // failure. Failure to inspect a request is a denial.
                    let mut raw = PWSTR::null();
                    let uri_result = args.Request().and_then(|request| request.Uri(&mut raw));
                    let uri = take_pwstr(raw);
                    if uri_result.is_err() || !origin.resource_allowed(&uri) {
                        if let Err(error) = args.SetResponse(&forbidden) {
                            if let Some(sender) = sender { let _ = sender.Stop(); }
                            return Err(error);
                        }
                    }
                    Ok(())
                })),
                &mut resource_token,
            )?;
            core.AddWebResourceRequestedFilter(w!("*"), COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL)?;
        }
        // If load fails, the local WebView's destructor closes native resources.
        // Do not surface an underlying error that might embed the bearer URL.
        webview.load_url(url).map_err(|_| anyhow::anyhow!("Не удалось загрузить локальную медиапанель"))?;
        ensure!(owner_alive.load(Ordering::Acquire), "Медиапанель остановилась при запуске");
        creation.armed = false;
        Ok(Self { webview: Some(webview), _context: context, resource_token, failure_token, owner_alive, failed })
    }

    /// One bounded generic failure; no renderer URL, SDP or token is returned.
    pub fn take_failure(&self) -> Option<String> {
        self.failed.swap(false, Ordering::AcqRel).then(|| "Медиапанель остановлена. Подключитесь к звонку снова.".into())
    }

    /// Bounds must already use the parent's client coordinate system. Prefer
    /// physical pixels after converting egui points with pixels_per_point.
    /// This does not steal focus on each resize/repaint.
    pub fn show_bounds(&self, bounds: Rect) -> Result<()> {
        ensure!(self.owner_alive.load(Ordering::Acquire), "Медиапанель остановлена");
        let view = self.webview.as_ref().context("Медиапанель закрыта")?;
        view.set_bounds(bounds)?;
        view.set_visible(true)?;
        Ok(())
    }

    /// Hide only the surface; the caller decides whether the call continues.
    pub fn hide(&self) -> Result<()> {
        if let Some(view) = &self.webview {
            view.set_visible(false)?;
            view.focus_parent()?;
        }
        Ok(())
    }
}

impl Drop for EmbeddedCall {
    fn drop(&mut self) {
        self.owner_alive.store(false, Ordering::Release);
        if let Some(view) = self.webview.take() {
            let _ = unsafe { view.webview().remove_ProcessFailed(self.failure_token) };
            let _ = unsafe { view.webview().remove_WebResourceRequested(self.resource_token) };
            // Wry's native Drop calls controller.Close and DestroyWindow(child).
            // No async JS acknowledgement is assumed here. The owner must send
            // engine Leave on native close/failure and own lease liveness.
            drop(view);
        }
    }
}

fn ensure_no_profile_override() -> Result<()> {
    // The Runtime gives these settings precedence over the supplied WebContext.
    // Refuse BEFORE creating it, rather than accessing an unintended profile and
    // detecting the mismatch afterwards. Never change OS/user policy settings.
    for name in ["WEBVIEW2_USER_DATA_FOLDER", "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER"] {
        ensure!(std::env::var_os(name).is_none(), "Встроенный звонок не может использовать внешнее переопределение профиля или Runtime ({name})");
    }
    // Conservative preflight: even an override for another application makes
    // this host unavailable. No policy value or user's folder is opened/read.
    for hive in [HKEY_CURRENT_USER,HKEY_LOCAL_MACHINE] {
        for key in [w!("Software\\Policies\\Microsoft\\Edge\\WebView2\\UserDataFolder"),w!("Software\\Policies\\Microsoft\\Edge\\WebView2\\BrowserExecutableFolder")] {
            for view in [KEY_WOW64_32KEY,KEY_WOW64_64KEY] {
                let mut handle=HKEY::default();
                let result=unsafe {RegOpenKeyExW(hive,key,None,KEY_READ|view,&mut handle)};
                if result.0==0 {let _=unsafe {RegCloseKey(handle)};anyhow::bail!("Политика Windows переопределяет профиль или Runtime WebView2. Встроенный звонок не открыт; обратитесь к администратору этой политики.");}
                ensure!(result==ERROR_FILE_NOT_FOUND,"Не удалось проверить политику профиля WebView2 (код {})",result.0);
            }
        }
    }
    Ok(())
}

fn runtime_registered() -> bool {
    // Explicit Evergreen registration avoids treating an installed Edge preview
    // channel as the production Runtime. Actual creation still handles failure.
    for (hive, key) in [
        (HKEY_CURRENT_USER, w!("Software\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}")),
        (HKEY_LOCAL_MACHINE, w!("SOFTWARE\\WOW6432Node\\Microsoft\\EdgeUpdate\\Clients\\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}")),
    ] {
        let mut text = [0u16; 128];
        let mut bytes = (text.len() * 2) as u32;
        let result = unsafe { RegGetValueW(hive, key, w!("pv"), RRF_RT_REG_SZ, None, Some(text.as_mut_ptr().cast()), Some(&mut bytes)) };
        if result.0 == 0 {
            let end = text.iter().position(|v| *v == 0).unwrap_or(text.len());
            if let Ok(value) = String::from_utf16(&text[..end]) {
                let parts: Vec<_> = value.split('.').collect();
                if parts.len() == 4 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) && parts.iter().any(|p| p.bytes().any(|b| b != b'0')) { return true; }
            }
        }
    }
    false
}

fn check_profile_path(path: &Path) -> Result<()> {
    ensure!(path.is_absolute(), "Профиль медиапанели должен иметь абсолютный путь");
    let mut current = PathBuf::new();
    for part in path.components() {
        ensure!(!matches!(part, Component::ParentDir | Component::CurDir), "Неверный путь профиля медиапанели");
        current.push(part.as_os_str());
        // A canonical Windows path starts with an extended drive/UNC prefix.
        // That prefix alone is not a filesystem object until RootDir is added.
        if matches!(part, Component::Prefix(_)) { continue; }
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(metadata.file_attributes() & 0x400 == 0, "Профиль медиапанели содержит reparse point"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {},
            Err(error) => return Err(error).context("Не удалось проверить профиль медиапанели"),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn canonical_windows_profile_paths_are_accepted() {
        let path=fs::canonicalize(std::env::temp_dir()).expect("existing Windows temp directory");
        check_profile_path(&path).expect("ordinary canonical path must remain usable");
    }
    fn own() -> LocalOrigin { LocalOrigin::from_call_url("http://127.0.0.1:49152/#token=opaque&room=abc&channel=def").expect("valid local test URL") }
    #[test] fn only_exact_loopback_root_is_a_call_target() {
        for value in ["https://127.0.0.1:49152/#token=x", "http://localhost:49152/#token=x", "http://127.0.0.1:0/#token=x", "http://127.0.0.1:49152.evil/#token=x", "http://127.0.0.1:49152@evil/#token=x", "http://127.0.0.1:49152/api/#token=x", "http://127.0.0.1:49152/", "http://127.0.0.1:49152/?x#token=x"] { assert!(LocalOrigin::from_call_url(value).is_err()); }
    }
    #[test] fn navigation_does_not_escape_to_pages_or_other_ports() {
        let own = own(); assert!(own.navigation_allowed("http://127.0.0.1:49152/#token=opaque")); assert!(own.navigation_allowed("http://127.0.0.1:49152/"));
        for value in ["http://127.0.0.1:49153/", "http://127.0.0.1:49152/api/state", "file:///C:/test", "https://example.com/", "data:text/html,test"] { assert!(!own.navigation_allowed(value)); }
    }
    #[test] fn resources_have_exact_authority_and_only_local_blob_or_image_data() {
        let own = own(); assert!(own.resource_allowed("http://127.0.0.1:49152/api/state")); assert!(own.resource_allowed("blob:http://127.0.0.1:49152/id")); assert!(own.resource_allowed("data:image/svg+xml,test"));
        for value in ["http://127.0.0.1:491520/", "http://127.0.0.1:49152.evil/", "http://127.0.0.1:49152@evil/", "blob:https://example.com/id", "data:text/javascript,alert(1)", "file:///C:/identity"] { assert!(!own.resource_allowed(value)); }
    }
}
