#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod capture;
mod chatgpt;
mod services;
mod vocab;

use serde::{Deserialize, Serialize};
use services::Result;
use std::{
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalSize, State, WebviewWindow, WindowEvent,
    ipc::Response,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
};
use tauri_plugin_global_shortcut::{GlobalShortcutExt, Shortcut, ShortcutState};
use vocab::{Card, Lexicon, SharedLexicon, dpapi_secret};

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Provider {
    Local,
    Gemini,
    Chatgpt,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    deck: String,
    provider: Provider,
    model: String,
    shortcut: String,
    startup: bool,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            deck: String::new(),
            provider: Provider::Local,
            model: "gemini-3.5-flash-lite".into(),
            shortcut: "Ctrl+Shift+F11".into(),
            startup: false,
        }
    }
}

fn read_settings(data: &[u8]) -> Option<Settings> {
    let mut document: serde_json::Value = serde_json::from_slice(data).ok()?;
    if document.get("shortcut").is_none()
        && let Some(copy) = document
            .get("shortcuts")
            .and_then(|keys| keys.get(0))
            .and_then(|key| key.as_str())
    {
        document["shortcut"] = serde_json::Value::String(copy.to_owned());
    }
    serde_json::from_value(document).ok()
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn keeps_the_existing_copy_shortcut_and_provider() {
        let settings = read_settings(br#"{"deck":"AutoAnki","provider":"chatgpt","shortcuts":["Ctrl+Alt+F7","Ctrl+Alt+F8","Ctrl+Alt+F9"]}"#).unwrap();
        assert_eq!(settings.deck, "AutoAnki");
        assert!(settings.provider == Provider::Chatgpt);
        assert_eq!(settings.shortcut, "Ctrl+Alt+F7");
    }
}

struct Snapshot {
    image: image::RgbaImage,
    jpeg: Vec<u8>,
}
struct App {
    directory: PathBuf,
    settings: Mutex<Settings>,
    registered: Mutex<Option<Shortcut>>,
    lexicon: Arc<SharedLexicon>,
    frame: Mutex<Option<Snapshot>>,
    busy: AtomicBool,
    downloading: AtomicBool,
    paused: AtomicBool,
    toast_id: AtomicU64,
    http: reqwest::Client,
    chatgpt: chatgpt::ChatGpt,
}

#[derive(Clone, Copy)]
enum Input {
    Copy,
    Ocr,
    Manual,
}

#[derive(Clone, Serialize)]
struct Toast {
    title: String,
    message: String,
    detail: String,
    error: bool,
}

#[derive(Clone, Serialize)]
struct Entry {
    term: String,
    translation: String,
    example: String,
    message: String,
    edit: bool,
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let error = "Ayarlar diske yazılamadı.";
    std::fs::create_dir_all(path.parent().ok_or(error)?).map_err(|_| error)?;
    let temporary = path.with_extension("saving");
    std::fs::write(&temporary, bytes)
        .and_then(|_| std::fs::rename(&temporary, path))
        .map_err(|_| error.into())
}

fn window(app: &AppHandle, label: &str) -> Result<WebviewWindow> {
    app.get_webview_window(label)
        .ok_or("Uygulama penceresi açılamadı.".into())
}

fn show(app: &AppHandle, label: &str) {
    if let Ok(w) = window(app, label) {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn startup(enabled: bool) -> Result<()> {
    // The preview has its own entry and never replaces an existing AutoAnki startup entry.
    let run = winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .create_subkey(r"Software\Microsoft\Windows\CurrentVersion\Run")
        .map_err(|_| "Windows başlangıç ayarı değiştirilemedi.")?
        .0;
    let name = "AutoAnki2";
    if enabled {
        let exe = std::env::current_exe().map_err(|_| "Uygulama konumu bulunamadı.")?;
        let command = format!("\"{}\" --startup", exe.display());
        run.set_value(name, &command)
            .map_err(|_| "Windows başlangıç ayarı değiştirilemedi.")?;
    } else if let Err(e) = run.delete_value(name)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err("Windows başlangıç ayarı değiştirilemedi.".into());
    }
    Ok(())
}

fn bind(app: &AppHandle, settings: &Settings) -> Result<()> {
    let state = app.state::<App>();
    let previous = *state.registered.lock().unwrap();
    let shortcut = settings
        .shortcut
        .parse::<Shortcut>()
        .map_err(|_| "Geçersiz kısayol.")?;
    if shortcut.mods.is_empty() {
        return Err("Kısayolda Ctrl, Shift, Alt veya Win kullan.".into());
    }
    if previous == Some(shortcut) {
        return Ok(());
    }
    app.global_shortcut().register(shortcut).map_err(|_| format!(
        "Windows {} kısayolunu kaydedemedi. Eski AutoAnki açıksa kapat veya farklı bir kombinasyon seç.", settings.shortcut))?;
    if let Some(previous) = previous
        && app.global_shortcut().unregister(previous).is_err()
    {
        let _ = app.global_shortcut().unregister(shortcut);
        return Err("Eski kısayol kaldırılamadı.".into());
    }
    *state.registered.lock().unwrap() = Some(shortcut);
    Ok(())
}

fn notify(app: &AppHandle, title: &str, message: &str, detail: &str, error: bool) {
    let event = Toast {
        title: title.into(),
        message: message.into(),
        detail: detail.into(),
        error,
    };
    let _ = app.emit_to("main", "activity", event.clone());
    if let Ok(w) = window(app, "toast") {
        if let Ok(Some(monitor)) = w.primary_monitor() {
            let area = monitor.work_area();
            let inset = (14. * monitor.scale_factor()) as i32;
            if let Ok(size) = w.outer_size() {
                let _ = w.set_position(PhysicalPosition::new(
                    area.position.x + area.size.width as i32 - size.width as i32 - inset,
                    area.position.y + area.size.height as i32 - size.height as i32 - inset,
                ));
            }
        }
        let state = app.state::<App>();
        let serial = state.toast_id.fetch_add(1, Ordering::Relaxed) + 1;
        let script = format!(
            "window.showToast?.({})",
            serde_json::to_string(&event).unwrap()
        );
        let _ = w.eval(script);
        let _ = w.show();
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            if app.state::<App>().toast_id.load(Ordering::Relaxed) == serial {
                let _ = w.hide();
            }
        });
    }
}

fn editor(app: &AppHandle, entry: Entry) {
    if let Ok(w) = window(app, "entry") {
        let _ = w.set_title(if entry.edit {
            "Kartı tamamla"
        } else {
            "Kelime ekle"
        });
        let _ = w.set_size(if entry.edit {
            tauri::LogicalSize::new(390., 275.)
        } else {
            tauri::LogicalSize::new(390., if entry.message.is_empty() { 54. } else { 92. })
        });
        let script = format!(
            "window.showEntry?.({})",
            serde_json::to_string(&entry).unwrap()
        );
        let _ = w.eval(script);
        show(app, "entry");
    }
}

#[tauri::command]
fn ui_kind(window: WebviewWindow) -> String {
    window.label().into()
}

#[tauri::command]
fn entry_feedback(window: WebviewWindow, edit: bool, error: bool) {
    if window.label() == "entry" {
        let (width, height) = if edit { (390., 275.) } else { (390., 54.) };
        let _ = window.set_size(tauri::LogicalSize::new(
            width,
            height + if error { 54. } else { 0. },
        ));
    }
}

#[tauri::command]
fn get_settings(state: State<'_, App>) -> Settings {
    state.settings.lock().unwrap().clone()
}

#[tauri::command]
fn chatgpt_account(state: State<'_, App>) -> Result<Option<String>> {
    state.chatgpt.account()
}

#[tauri::command]
async fn connect_chatgpt(state: State<'_, App>) -> Result<String> {
    state.chatgpt.connect().await
}

#[tauri::command]
async fn disconnect_chatgpt(state: State<'_, App>) -> Result<()> {
    state.chatgpt.disconnect().await
}

#[tauri::command]
async fn list_decks(state: State<'_, App>) -> Result<Vec<String>> {
    services::decks(&state.http).await
}

#[tauri::command]
async fn create_deck(name: String, state: State<'_, App>) -> Result<()> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 100 {
        return Err("Geçerli bir deste adı gir.".into());
    }
    services::anki(&state.http, "createDeck", serde_json::json!({"deck": name})).await?;
    Ok(())
}

#[tauri::command]
fn save_settings(
    app: AppHandle,
    state: State<'_, App>,
    settings: Settings,
    api_key: String,
) -> Result<()> {
    let previous = state.settings.lock().unwrap().clone();
    if settings.deck.trim().is_empty() {
        return Err("Önce bir Anki destesi seç.".into());
    }
    if settings.provider == Provider::Gemini
        && (settings.model.trim().is_empty()
            || !settings
                .model
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')))
    {
        return Err("Geçerli bir Gemini model adı gir.".into());
    }
    let secret = state.directory.join("gemini.dat");
    if settings.provider == Provider::Gemini
        && api_key.trim().is_empty()
        && dpapi_secret(&secret, None)?.is_none()
    {
        return Err("Gemini API anahtarı gir.".into());
    }
    if settings.provider == Provider::Chatgpt && state.chatgpt.account()?.is_none() {
        return Err("Önce ChatGPT hesabını bağla.".into());
    }
    let active = !state.paused.load(Ordering::Acquire);
    if active {
        bind(&app, &settings)?;
    }
    let save = (|| {
        if !api_key.trim().is_empty() {
            dpapi_secret(&secret, Some(api_key.trim()))?;
        }
        if settings.startup != previous.startup {
            startup(settings.startup)?;
        }
        let data = serde_json::to_vec_pretty(&settings).map_err(|_| "Ayarlar yazılamadı.")?;
        write_atomic(&state.directory.join("settings.json"), &data)
    })();
    if let Err(error) = save {
        if active {
            let _ = bind(&app, &previous);
        }
        if settings.startup != previous.startup {
            let _ = startup(previous.startup);
        }
        return Err(error);
    }
    *state.settings.lock().unwrap() = settings;
    Ok(())
}

#[tauri::command]
fn offline_ready(state: State<'_, App>) -> bool {
    Lexicon::files_exist(&state.directory)
}

fn warm_offline(app: &AppHandle) {
    let state = app.state::<App>();
    if !Lexicon::files_exist(&state.directory) {
        return;
    }
    let dir = state.directory.clone();
    let lexicon = state.lexicon.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut lexicon = lexicon.lock().unwrap();
        if lexicon.is_none() {
            *lexicon = Lexicon::cached(&dir).ok();
        }
    });
}

#[tauri::command]
async fn install_offline(state: State<'_, App>) -> Result<()> {
    if state.downloading.swap(true, Ordering::AcqRel) {
        return Err("Yerel veri hazırlığı devam ediyor.".into());
    }
    let dir = state.directory.clone();
    let result =
        tauri::async_runtime::spawn_blocking(move || Lexicon::load_or_download(&dir)).await;
    state.downloading.store(false, Ordering::Release);
    *state.lexicon.lock().unwrap() = Some(result.map_err(|_| "Yerel veri hazırlanamadı.")??);
    Ok(())
}

#[tauri::command]
fn dismiss(app: AppHandle, window: WebviewWindow) {
    if window.label() == "capture" {
        cancel_capture(&app);
    }
    let _ = window.hide();
}

#[tauri::command]
fn entry_ocr(app: AppHandle, window: WebviewWindow) -> Result<()> {
    if window.label() != "entry" {
        return Err("Kelime kutusu açık değil.".into());
    }
    if app.state::<App>().busy.load(Ordering::Acquire) {
        return Err("Önceki işlem tamamlanıyor.".into());
    }
    begin(&app, Input::Ocr);
    Ok(())
}

#[tauri::command]
fn capture_image(state: State<'_, App>) -> Result<Response> {
    let state = state.frame.lock().unwrap();
    let bytes = &state.as_ref().ok_or("Ekran görüntüsü hazır değil.")?.jpeg;
    Ok(Response::new(bytes.clone()))
}

#[tauri::command]
async fn capture_region(
    app: AppHandle,
    state: State<'_, App>,
    region: capture::Region,
) -> Result<()> {
    let image = state
        .frame
        .lock()
        .unwrap()
        .take()
        .ok_or("Ekran seçimi artık açık değil.")?
        .image;
    let _ = window(&app, "capture").and_then(|w| w.hide().map_err(|e| e.to_string()));
    let result =
        tauri::async_runtime::spawn_blocking(move || capture::recognize(&region.crop(&image)?))
            .await;
    let result = match result {
        Ok(Ok(text)) => process(&app, &text, None).await,
        Ok(Err(err)) => Err(err),
        Err(_) => Err("OCR işlemi tamamlanamadı.".into()),
    };
    end_job(&app, result);
    Ok(())
}

#[tauri::command]
async fn submit_entry(
    app: AppHandle,
    state: State<'_, App>,
    term: String,
    draft: Option<Card>,
) -> Result<()> {
    if state.busy.swap(true, Ordering::AcqRel) {
        return Err("Önceki işlem tamamlanıyor.".into());
    }
    let result = process(&app, &term, draft).await;
    state.busy.store(false, Ordering::Release);
    result
}

async fn process(app: &AppHandle, input: &str, draft: Option<Card>) -> Result<()> {
    let term = vocab::term(input)?;
    let state = app.state::<App>();
    let settings = state.settings.lock().unwrap().clone();
    if settings.deck.is_empty() {
        show(app, "main");
        return Err("Önce ayarlardan hedef Anki destesini seç.".into());
    }
    services::preflight(&state.http, &settings.deck, &term).await?;
    let mut used_fallback = false;
    let card = if let Some(card) = draft {
        card
    } else {
        let remote = match settings.provider {
            Provider::Local => None,
            Provider::Chatgpt => Some(state.chatgpt.card(&term).await),
            Provider::Gemini => Some(
                match dpapi_secret(&state.directory.join("gemini.dat"), None) {
                    Ok(secret) => {
                        services::gemini(
                            &state.http,
                            &secret.unwrap_or_default(),
                            &settings.model,
                            &term,
                        )
                        .await
                    }
                    Err(error) => Err(error),
                },
            ),
        };
        if let Some(Ok(card)) = remote {
            card
        } else {
            let remote_error = remote.and_then(Result::err);
            used_fallback = remote_error.is_some();
            let dir = state.directory.clone();
            let lexicon = state.lexicon.clone();
            let input = term.clone();
            let lookup = tauri::async_runtime::spawn_blocking(move || {
                let mut lexicon = lexicon.lock().unwrap();
                if lexicon.is_none() {
                    *lexicon = Some(Lexicon::cached(&dir)?);
                }
                let lexicon = lexicon.as_ref().unwrap();
                Ok::<_, String>(match lexicon.lookup(&input) {
                    Ok(card) => (
                        card,
                        "Bu ifade için yerel örnek bulunamadı. Bir cümle yazabilirsin.".into(),
                    ),
                    Err(error) => (
                        Card {
                            translation: String::new(),
                            example: lexicon.example(&input).unwrap_or_default(),
                        },
                        error,
                    ),
                })
            })
            .await
            .map_err(|_| "Çevrimdışı sözlük açılamadı.".to_owned())
            .and_then(|result| result);
            let (card, message) = lookup.map_err(|error| match &remote_error {
                Some(remote_error) => format!("{remote_error} {error}"),
                None => error,
            })?;
            if card.translation.is_empty() || card.example.is_empty() {
                let message = if used_fallback {
                    format!("Çevrimdışı sözlük: {message}")
                } else {
                    message
                };
                editor(
                    app,
                    Entry {
                        term,
                        translation: card.translation,
                        example: card.example,
                        message,
                        edit: true,
                    },
                );
                return Ok(());
            }
            card
        }
    };
    services::add(&state.http, &settings.deck, &term, &card).await?;
    if let Ok(w) = window(app, "entry") {
        let _ = w.hide();
    }
    let title = if used_fallback {
        "Anki’ye eklendi · Offline"
    } else {
        "Anki’ye eklendi"
    };
    notify(app, title, &term, &card.translation, false);
    Ok(())
}

fn end_job(app: &AppHandle, result: Result<()>) {
    app.state::<App>().busy.store(false, Ordering::Release);
    if let Err(error) = result {
        notify(app, "Kart eklenemedi", &error, "", true);
    }
}

fn cancel_capture(app: &AppHandle) {
    if app.state::<App>().frame.lock().unwrap().take().is_some() {
        app.state::<App>().busy.store(false, Ordering::Release);
    }
}

fn manual_entry(app: &AppHandle, message: String) {
    if window(app, "entry").ok().and_then(|w| w.is_visible().ok()) == Some(true) {
        show(app, "entry");
        return;
    }
    editor(
        app,
        Entry {
            term: String::new(),
            translation: String::new(),
            example: String::new(),
            message,
            edit: false,
        },
    );
}

fn begin(app: &AppHandle, input: Input) {
    let state = app.state::<App>();
    if state.busy.load(Ordering::Acquire) {
        notify(
            app,
            "AutoAnki meşgul",
            "Önceki işlem tamamlanıyor.",
            "",
            false,
        );
        return;
    }
    if matches!(input, Input::Manual) {
        manual_entry(app, String::new());
        return;
    }
    if matches!(input, Input::Copy)
        && window(app, "entry").ok().and_then(|w| w.is_focused().ok()) == Some(true)
    {
        return;
    }
    if state.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if matches!(input, Input::Copy) {
            let hwnd = window(&app, "main")
                .and_then(|w| w.hwnd().map_err(|e| e.to_string()))
                .map(|hwnd| hwnd.0 as isize);
            let capture = tauri::async_runtime::spawn_blocking(move || {
                capture::copy_selection(windows::Win32::Foundation::HWND(hwnd? as *mut _))
            })
            .await;
            let result = match capture {
                Ok(Ok(Some(text))) => process(&app, &text, None).await,
                Ok(Ok(None)) => {
                    manual_entry(&app, String::new());
                    Ok(())
                }
                Ok(Err(error)) => {
                    manual_entry(&app, error);
                    Ok(())
                }
                Err(_) => Err("Metin yakalanamadı.".into()),
            };
            end_job(&app, result);
        } else {
            if let Err(error) = open_capture(&app).await {
                end_job(&app, Err(error));
            }
        }
    });
}

async fn hide_ocr_windows(app: &AppHandle) -> Result<()> {
    let (done, finished) = tokio::sync::oneshot::channel();
    let app_handle = app.clone();
    let error = "OCR için pencereler gizlenemedi.";
    app.run_on_main_thread(move || {
        let result = ["entry", "toast", "capture"]
            .into_iter()
            .try_for_each(|label| {
                let hwnd = window(&app_handle, label)?
                    .hwnd()
                    .map_err(|_| error.to_owned())?;
                capture::hide_before_capture(windows::Win32::Foundation::HWND(hwnd.0))
            });
        let _ = done.send(result);
    })
    .map_err(|_| error)?;
    tokio::time::timeout(Duration::from_secs(1), finished)
        .await
        .map_err(|_| error)?
        .map_err(|_| error)?
}

async fn open_capture(app: &AppHandle) -> Result<()> {
    let w = window(app, "capture")?;
    let cursor = w.cursor_position().map_err(|_| "Fare konumu bulunamadı.")?;
    let monitor = w
        .monitor_from_point(cursor.x, cursor.y)
        .map_err(|_| "Ekran bulunamadı.")?
        .ok_or("Fare imlecini okunacak ekrana getir.")?;
    let pos = *monitor.position();
    let size = *monitor.size();
    hide_ocr_windows(app).await?;
    let snapshot = tauri::async_runtime::spawn_blocking(move || {
        capture::wait_for_release()?;
        capture::flush_desktop()?;
        let image = capture::screenshot(pos.x, pos.y, size.width, size.height)?;
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 77)
            .encode_image(&image::DynamicImage::ImageRgba8(image.clone()).into_rgb8())
            .map_err(|_| "Ekran önizlemesi hazırlanamadı.")?;
        Ok::<_, String>(Snapshot { image, jpeg })
    })
    .await
    .map_err(|_| "Ekran yakalama tamamlanamadı.")??;
    let error = "Ekran seçim penceresi açılamadı.";
    w.set_size(PhysicalSize::new(size.width, size.height))
        .map_err(|_| error)?;
    w.set_position(PhysicalPosition::new(pos.x, pos.y))
        .map_err(|_| error)?;
    *app.state::<App>().frame.lock().unwrap() = Some(snapshot);
    if w.eval("window.showCapture?.()")
        .and_then(|_| w.show())
        .and_then(|_| w.set_focus())
        .is_err()
    {
        cancel_capture(app);
        return Err(error.into());
    }
    Ok(())
}

fn install_tray(app: &AppHandle) -> tauri::Result<()> {
    let copy = MenuItem::with_id(app, "copy", "Seçili metni ekle", true, None::<&str>)?;
    let ocr = MenuItem::with_id(app, "ocr", "Ekrandan oku", true, None::<&str>)?;
    let entry = MenuItem::with_id(app, "manual", "Kelime yaz", true, None::<&str>)?;
    let settings = MenuItem::with_id(app, "settings", "Ayarlar", true, None::<&str>)?;
    let pause = MenuItem::with_id(app, "pause", "Kısayolu duraklat", true, None::<&str>)?;
    let exit = MenuItem::with_id(app, "exit", "Çıkış", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&copy, &ocr, &entry, &settings, &pause, &exit])?;
    let icon = app.default_window_icon().cloned().unwrap_or_else(|| {
        tauri::image::Image::new_owned(vec![171, 235, 182, 255].repeat(32 * 32), 32, 32)
    });
    TrayIconBuilder::with_id("autoanki")
        .icon(icon)
        .tooltip("AutoAnki")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if matches!(
                event,
                TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                }
            ) {
                show(tray.app_handle(), "main");
            }
        })
        .on_menu_event(move |app, event| match event.id().as_ref() {
            "settings" => show(app, "main"),
            "copy" => begin(app, Input::Copy),
            "ocr" => begin(app, Input::Ocr),
            "manual" => begin(app, Input::Manual),
            "pause" => {
                let state = app.state::<App>();
                let paused = state.paused.load(Ordering::Relaxed);
                if paused {
                    let settings = state.settings.lock().unwrap().clone();
                    match bind(app, &settings) {
                        Ok(()) => {
                            state.paused.store(false, Ordering::Relaxed);
                            let _ = pause.set_text("Kısayolu duraklat");
                        }
                        Err(error) => notify(app, "Kısayol açılamadı", &error, "", true),
                    }
                } else if app.global_shortcut().unregister_all().is_ok() {
                    *state.registered.lock().unwrap() = None;
                    state.paused.store(true, Ordering::Relaxed);
                    let _ = pause.set_text("Kısayolu aç");
                }
            }
            "exit" => app.exit(0),
            _ => {}
        })
        .build(app)?;
    Ok(())
}

fn main() {
    if std::env::args().any(|arg| arg == "--check-language-data") {
        let start = std::time::Instant::now();
        let lexicon = Lexicon::cached(Path::new("data-cache")).expect("language data");
        println!("Language data load: {:?}", start.elapsed());
        for text in [
            "apple",
            "tractable",
            "take off",
            "ephemeral",
            "ubiquitous",
            "run",
        ] {
            let start = std::time::Instant::now();
            println!("{text}: {:?} ({:?})", lexicon.lookup(text), start.elapsed());
        }
        return;
    }
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::args()
        .skip_while(|arg| arg != "--check-ocr")
        .nth(1)
    {
        let bytes = std::fs::read(path).expect("OCR fixture");
        let image = image::load_from_memory(&bytes)
            .expect("OCR image")
            .into_luma8();
        let start = std::time::Instant::now();
        println!(
            "Recognized: {} ({:?})",
            capture::recognize(&image).expect("Windows OCR"),
            start.elapsed()
        );
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if !args.iter().any(|x| x == "--startup") {
                show(app, "main");
            }
        }))
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, shortcut, event| {
                    if event.state() != ShortcutState::Pressed {
                        return;
                    }
                    let state = app.state::<App>();
                    if state.paused.load(Ordering::Relaxed) {
                        return;
                    }
                    let registered = *state.registered.lock().unwrap();
                    if registered == Some(*shortcut) {
                        begin(app, Input::Copy);
                    }
                })
                .build(),
        )
        .setup(|app| {
            let mut directory = app.path().app_local_data_dir()?;
            if cfg!(debug_assertions)
                && let Some(path) = std::env::var_os("AUTOANKI_TEST_DATA")
            {
                directory = path.into();
            }
            let stored = std::fs::read(directory.join("settings.json"))
                .ok()
                .and_then(|data| read_settings(&data));
            let settings = stored.clone().unwrap_or_default();
            let http = reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            let chatgpt = chatgpt::ChatGpt::new(directory.clone(), http.clone());
            app.manage(App {
                directory,
                settings: Mutex::new(settings.clone()),
                registered: Mutex::new(None),
                lexicon: Arc::new(Mutex::new(None)),
                frame: Mutex::new(None),
                busy: AtomicBool::new(false),
                downloading: AtomicBool::new(false),
                paused: AtomicBool::new(false),
                toast_id: AtomicU64::new(0),
                http,
                chatgpt,
            });
            for config in &app.config().app.windows {
                tauri::WebviewWindowBuilder::from_config(app, config)?.build()?;
            }
            install_tray(app.handle())?;
            warm_offline(app.handle());
            if stored.is_some()
                && let Err(error) = bind(app.handle(), &settings)
            {
                notify(app.handle(), "Kısayol çakışması", &error, "", true);
                show(app.handle(), "main");
            } else if !std::env::args().any(|x| x == "--startup") || stored.is_none() {
                show(app.handle(), "main");
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                if window.label() == "capture" {
                    cancel_capture(window.app_handle());
                }
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            ui_kind,
            entry_feedback,
            get_settings,
            chatgpt_account,
            connect_chatgpt,
            disconnect_chatgpt,
            list_decks,
            create_deck,
            save_settings,
            offline_ready,
            install_offline,
            dismiss,
            entry_ocr,
            capture_image,
            capture_region,
            submit_entry
        ])
        .run(tauri::generate_context!())
        .expect("AutoAnki başlatılamadı");
}
