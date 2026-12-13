use crate::webview_bridge::{
    AudioQuality, EngineEvent, PlaybackState, ResolvedStreamPayload, StreamResolution,
    UserPlaylist, get_url_log_line, load_persisted_arl, persist_login_credentials,
    webview_data_dir,
};
use gtk::prelude::*;
use java_script_core::ValueExt;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::unix::fs::PermissionsExt;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use webkit2gtk::{
    CookieManagerExt, CookiePersistentStorage, HardwareAccelerationPolicy, LoadEvent, SettingsExt,
    UserContentInjectedFrames, UserContentManager, UserContentManagerExt, UserScript,
    UserScriptInjectionTime, WebContext, WebContextExt, WebView, WebViewExt, WebViewExtManual,
    WebsiteDataManager,
};

struct AuthProgress {
    user_id: Option<u64>,
    arl: Option<String>,
    save_error_reported: bool,
    completed: bool,
}

pub(crate) fn spawn(
    events: Sender<EngineEvent>,
    login_visible: Arc<Mutex<bool>>,
    playback_commands: Receiver<String>,
    stream_tx: Sender<StreamResolution>,
    reload_web: Arc<AtomicBool>,
    bootstrap_script: String,
) -> Sender<bool> {
    let (commands_tx, commands_rx) = mpsc::channel();
    let visible_on_init_failure = Arc::clone(&login_visible);
    thread::spawn(move || {
        if let Err(error) = gtk::init() {
            let _ = events.send(EngineEvent::ActionResult {
                success: false,
                message: format!("Deezer giriş penceresi başlatılamadı: {error}"),
                kind: "login_error".to_string(),
                track_id: 0,
                playlist_id: 0,
            });
            let _ = events.send(EngineEvent::LoginWindowClosed);
            if let Ok(mut visible) = visible_on_init_failure.lock() {
                *visible = false;
            }
            return;
        }

        run_auth_window(
            commands_rx,
            playback_commands,
            stream_tx,
            reload_web,
            bootstrap_script,
            events,
            login_visible,
        );
    });
    commands_tx
}

fn run_auth_window(
    commands: mpsc::Receiver<bool>,
    playback_commands: Receiver<String>,
    stream_tx: Sender<StreamResolution>,
    reload_web: Arc<AtomicBool>,
    bootstrap_script: String,
    events: Sender<EngineEvent>,
    login_visible: Arc<Mutex<bool>>,
) {
    let data_dir = webview_data_dir();
    let website_data_dir = data_dir.join("WebsiteData");
    let website_cache_dir = data_dir.join("WebsiteCache");
    for path in [&data_dir, &website_data_dir, &website_cache_dir] {
        if let Err(error) = std::fs::create_dir_all(path)
            .and_then(|()| std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)))
        {
            let _ = events.send(EngineEvent::ActionResult {
                success: false,
                message: format!("WebKitGTK profil klasörü hazırlanamadı: {error}"),
                kind: "login_error".to_string(),
                track_id: 0,
                playlist_id: 0,
            });
            return;
        }
    }
    let data_manager = WebsiteDataManager::builder()
        .base_data_directory(website_data_dir.to_string_lossy().into_owned())
        .base_cache_directory(website_cache_dir.to_string_lossy().into_owned())
        .build();
    let context = WebContext::with_website_data_manager(&data_manager);
    let Some(cookie_manager) = context.cookie_manager() else {
        let _ = events.send(EngineEvent::ActionResult {
            success: false,
            message: "WebKitGTK çerez yöneticisi başlatılamadı.".to_string(),
            kind: "login_error".to_string(),
            track_id: 0,
            playlist_id: 0,
        });
        return;
    };
    let cookie_path = data_dir.join("cookies.sqlite");
    cookie_manager.set_persistent_storage(
        &cookie_path.to_string_lossy(),
        CookiePersistentStorage::Sqlite,
    );

    let content_manager = UserContentManager::new();
    if !content_manager.register_script_message_handler("nocturne") {
        let _ = events.send(EngineEvent::ActionResult {
            success: false,
            message: "WebKitGTK ses köprüsü kaydedilemedi.".to_string(),
            kind: "playback_error".to_string(),
            track_id: 0,
            playlist_id: 0,
        });
        return;
    }
    content_manager.add_script(&UserScript::new(
        &bootstrap_script,
        UserContentInjectedFrames::TopFrame,
        UserScriptInjectionTime::Start,
        &[],
        &[],
    ));

    let playback_window = gtk::Window::new(gtk::WindowType::Toplevel);
    playback_window.set_title("Nocturne API Bridge");
    playback_window.set_role("nocturne-api-bridge");
    playback_window.set_type_hint(gtk::gdk::WindowTypeHint::Utility);
    playback_window.set_default_size(1, 1);
    playback_window.set_decorated(false);
    playback_window.set_resizable(false);
    playback_window.set_skip_taskbar_hint(true);
    playback_window.set_skip_pager_hint(true);
    playback_window.set_accept_focus(false);
    playback_window.set_focus_on_map(false);
    playback_window.set_opacity(0.0);
    playback_window.move_(-32000, -32000);
    playback_window.connect_realize(|win| {
        win.set_skip_taskbar_hint(true);
        win.set_skip_pager_hint(true);
        if let Some(gdk_win) = win.window() {
            gdk_win.set_skip_taskbar_hint(true);
            gdk_win.set_skip_pager_hint(true);
            gdk_win.set_accept_focus(false);
        }
    });

    let playback_view =
        WebView::new_with_context_and_user_content_manager(&context, &content_manager);
    if let Some(settings) = WebViewExt::settings(&playback_view) {
        settings.set_media_playback_requires_user_gesture(false);
        settings.set_media_playback_allows_inline(true);
        settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
        settings.set_enable_smooth_scrolling(false);
        settings.set_enable_page_cache(false);
    }
    playback_window.add(&playback_view);
    playback_view.show();
    playback_window.realize();
    playback_window.hide();

    let playback_ready = Rc::new(Cell::new(false));
    let pending_commands = Rc::new(RefCell::new(VecDeque::<String>::new()));
    let events_for_bridge = events.clone();
    let ready_for_bridge = Rc::clone(&playback_ready);
    content_manager.connect_script_message_received(Some("nocturne"), move |_, message| {
        let Some(raw) = message.js_value().map(|value| value.to_str().to_string()) else {
            return;
        };
        let Ok(payload) = serde_json::from_str::<Value>(&raw) else {
            return;
        };

        match payload.get("type").and_then(Value::as_str) {
            Some("ready") => {
                ready_for_bridge.set(true);
                let _ = events_for_bridge.send(EngineEvent::Ready);
            }
            Some("play_stream") => {
                let _ = stream_tx.send(StreamResolution::Resolved(
                    ResolvedStreamPayload::from_message(&payload),
                ));
            }
            Some("prefetch_stream" | "prefetch_error") => {
                let _ = stream_tx.send(StreamResolution::prefetch_from_message(&payload));
            }
            Some("state") => {
                if let Ok(state) = serde_json::from_value::<PlaybackState>(payload) {
                    let _ = events_for_bridge.send(EngineEvent::State(state));
                }
            }
            Some("user_id") => {
                if let Some(uid) = payload.get("user_id").and_then(Value::as_u64)
                    && uid > 0
                {
                    let _ = events_for_bridge.send(EngineEvent::UserId(uid));
                }
            }
            Some("playlists") => {
                if let Some(items_val) = payload.get("items")
                    && let Ok(items) = serde_json::from_value::<Vec<UserPlaylist>>(items_val.clone())
                {
                    let _ = events_for_bridge.send(EngineEvent::Playlists(items));
                }
            }
            Some("action_result") => {
                let success = payload
                    .get("success")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let message = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let kind = payload
                    .get("kind")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let track_id = payload.get("track_id").and_then(Value::as_u64).unwrap_or(0);
                let playlist_id = payload
                    .get("playlist_id")
                    .and_then(Value::as_u64)
                    .unwrap_or(0);
                let _ = events_for_bridge.send(EngineEvent::ActionResult {
                    success,
                    message,
                    kind,
                    track_id,
                    playlist_id,
                });
            }
            Some("eq_applied") => {
                let applied = payload
                    .get("applied")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let _ = events_for_bridge.send(EngineEvent::EqApplied(applied));
            }
            Some("quality_applied") => {
                let quality = match payload.get("quality").and_then(Value::as_str) {
                    Some("STANDARD") | Some("standard") => AudioQuality::Standard,
                    Some("HIGH") | Some("high") => AudioQuality::High,
                    Some("MASTER") | Some("master") => AudioQuality::Master,
                    _ => AudioQuality::HiFi,
                };
                if let Some(format) = payload.get("actual_format").and_then(Value::as_str) {
                    let safe_format = match format {
                        "FLAC" | "MP3_320" | "MP3_128" => format,
                        _ => "other",
                    };
                    eprintln!(
                        "[Nocturne] Deezer akış biçimi: quality={}, format={safe_format}",
                        quality.as_str()
                    );
                }
                let _ = events_for_bridge.send(EngineEvent::QualityApplied(quality));
            }
            Some("playback_diagnostic") => {
                let stage = payload.get("stage").and_then(Value::as_str).unwrap_or("");
                match stage {
                    "session_check" => {
                        let http_status = payload
                            .get("http_status")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let authenticated = payload
                            .get("authenticated")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        eprintln!(
                            "[Nocturne] Deezer oturum kontrolü: HTTP {http_status}, oturum geçerli: {authenticated}."
                        );
                        if authenticated {
                            let _ = stream_tx.send(StreamResolution::SessionVerified);
                        }
                    }
                    "get_url_request" | "get_url_response" => {
                        if let Some(line) = get_url_log_line(&payload) {
                            eprintln!("{line}");
                        }
                    }
                    _ => {}
                }
            }
            Some("ended") => {
                let _ = events_for_bridge.send(EngineEvent::TrackEnded);
            }
            Some("playback_error") => {
                // Motorun yükleme durumunu bilmesi gerektiği için köprü işler.
                let _ = stream_tx.send(StreamResolution::failure_from_message(&payload));
            }
            _ => {}
        }
    });

    let pending_for_load = Rc::clone(&pending_commands);
    let ready_for_load = Rc::clone(&playback_ready);
    playback_view.connect_load_changed(move |view, event| {
        if event == LoadEvent::Started {
            ready_for_load.set(false);
            return;
        }
        if event != LoadEvent::Finished {
            return;
        }
        if ready_for_load.get() {
            for payload in pending_for_load.borrow_mut().drain(..) {
                view.run_javascript(
                    &format!("window.__nocturneHandleMessage({payload});"),
                    None::<&webkit2gtk::gio::Cancellable>,
                    |_| {},
                );
            }
        }
    });
    let load_failed = Rc::new(Cell::new(false));
    let load_failed_for_signal = Rc::clone(&load_failed);
    let events_for_load_failure = events.clone();
    playback_view.connect_load_failed(move |_, _, uri, error| {
        load_failed_for_signal.set(true);
        let _ = (uri, error);
        let _ = events_for_load_failure.send(EngineEvent::ActionResult {
            success: false,
            message: "Deezer API WebView yüklenemedi.".to_string(),
            kind: "playback_error".to_string(),
            track_id: 0,
            playlist_id: 0,
        });
        false
    });
    let events_for_process_failure = events.clone();
    playback_view.connect_web_process_terminated(move |_, reason| {
        let _ = events_for_process_failure.send(EngineEvent::ActionResult {
            success: false,
            message: format!("WebKitGTK köprü işlemi sonlandı: {reason:?}"),
            kind: "playback_error".to_string(),
            track_id: 0,
            playlist_id: 0,
        });
    });

    playback_window.set_skip_taskbar_hint(true);
    playback_window.set_skip_pager_hint(true);
    if let Some(arl) = load_persisted_arl() {
        eprintln!(
            "[Nocturne] Kaydedilmiş Deezer oturumu bulundu; güvenli çerez geri yüklemesi başlatılıyor."
        );
        let mut cookie = soup::Cookie::new("arl", &arl, ".deezer.com", "/", 31_536_000);
        cookie.set_secure(true);
        cookie.set_http_only(true);
        let playback_view = playback_view.clone();
        let events_for_cookie_restore = events.clone();
        cookie_manager.add_cookie(
            &mut cookie,
            None::<&webkit2gtk::gio::Cancellable>,
            move |result| {
                match result {
                    Ok(()) => {
                        eprintln!(
                            "[Nocturne] Kaydedilmiş Deezer oturumu WebKit çerez deposuna yüklendi."
                        );
                    }
                    Err(error) => {
                        eprintln!("[Nocturne] Kaydedilmiş Deezer oturum çerezi yüklenemedi.");
                        let _ = events_for_cookie_restore.send(EngineEvent::ActionResult {
                            success: false,
                            message: format!(
                                "Kaydedilmiş Deezer oturumu geri yüklenemedi: {error}"
                            ),
                            kind: "login_error".to_string(),
                            track_id: 0,
                            playlist_id: 0,
                        });
                    }
                }
                playback_view.load_uri("https://www.deezer.com/");
            },
        );
    } else {
        eprintln!("[Nocturne] Kaydedilmiş Deezer oturumu yok; Deezer giriş bekleniyor.");
        playback_view.load_uri("https://www.deezer.com/");
    }

    let window = gtk::Window::new(gtk::WindowType::Toplevel);
    window.set_title("Deezer Oturumu");
    window.set_default_size(980, 720);
    window.set_position(gtk::WindowPosition::Center);
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);

    let web_view = WebView::with_context(&context);
    if let Some(settings) = WebViewExt::settings(&web_view) {
        settings.set_hardware_acceleration_policy(HardwareAccelerationPolicy::Never);
    }

    window.add(&web_view);
    let page_loaded = Rc::new(Cell::new(false));
    let progress = Rc::new(RefCell::new(AuthProgress {
        user_id: None,
        arl: None,
        save_error_reported: false,
        completed: false,
    }));

    let window_for_close = window.clone();
    let visible_for_close = Arc::clone(&login_visible);
    let events_for_close = events.clone();
    window.connect_delete_event(move |_, _| {
        window_for_close.hide();
        window_for_close.set_skip_taskbar_hint(true);
        window_for_close.set_skip_pager_hint(true);
        if let Ok(mut visible) = visible_for_close.lock() {
            *visible = false;
        }
        let _ = events_for_close.send(EngineEvent::LoginWindowClosed);
        webkit2gtk::glib::Propagation::Stop
    });

    let progress_for_title = Rc::clone(&progress);
    let events_for_title = events.clone();
    let window_for_title = window.clone();
    let visible_for_title = Arc::clone(&login_visible);
    let playback_view_for_login = playback_view.clone();
    web_view.connect_title_notify(move |view| {
        let Some(uid) = view
            .title()
            .and_then(|title| {
                title
                    .strip_prefix("NOCTURNE_AUTH_USER_ID:")
                    .map(str::to_owned)
            })
            .and_then(|uid| uid.parse::<u64>().ok())
            .filter(|uid| *uid > 0)
        else {
            return;
        };
        progress_for_title.borrow_mut().user_id = Some(uid);
        complete_login(
            &progress_for_title,
            &events_for_title,
            &window_for_title,
            &visible_for_title,
            &playback_view_for_login,
        );
    });

    let script_progress = Rc::clone(&progress);
    web_view.connect_load_changed(move |view, event| {
        if event != LoadEvent::Finished {
            return;
        }

        view.run_javascript(
            r#"
                (() => {
                    if (window.__nocturneAuthPoll) clearInterval(window.__nocturneAuthPoll);
                    const checkLogin = async () => {
                        try {
                            const response = await fetch(
                                'https://www.deezer.com/ajax/gw-light.php?method=deezer.getUserData&input=3&api_version=1.0&api_token=null',
                                { method: 'POST', credentials: 'include', body: '{}' }
                            );
                            const data = await response.json();
                            const userId = Number(data?.results?.USER?.USER_ID || 0);
                            if (userId > 0) document.title = 'NOCTURNE_AUTH_USER_ID:' + userId;
                        } catch (_) {}
                    };
                    checkLogin();
                    window.__nocturneAuthPoll = setInterval(checkLogin, 2000);
                })();
            "#,
            None::<&webkit2gtk::gio::Cancellable>,
            |_| {},
        );
        script_progress.borrow_mut().user_id = None;
    });

    if let Some(cookie_manager) = web_view
        .context()
        .and_then(|context| context.cookie_manager())
    {
        let cookie_check_in_flight = Rc::new(Cell::new(false));
        let cookie_error_reported = Rc::new(Cell::new(false));
        let manager_for_poll = cookie_manager.clone();
        let progress_for_poll = Rc::clone(&progress);
        let events_for_poll = events.clone();
        let window_for_poll = window.clone();
        let visible_for_poll = Arc::clone(&login_visible);
        let playback_view_for_cookie = playback_view.clone();
        webkit2gtk::glib::timeout_add_local(Duration::from_secs(2), move || {
            if !visible_for_poll
                .lock()
                .map(|visible| *visible)
                .unwrap_or(false)
            {
                return webkit2gtk::glib::ControlFlow::Continue;
            }
            if cookie_check_in_flight.replace(true) {
                return webkit2gtk::glib::ControlFlow::Continue;
            }

            let progress_for_cookie = Rc::clone(&progress_for_poll);
            let events_for_cookie = events_for_poll.clone();
            let window_for_cookie = window_for_poll.clone();
            let visible_for_cookie = Arc::clone(&visible_for_poll);
            let check_in_flight = Rc::clone(&cookie_check_in_flight);
            let error_reported = Rc::clone(&cookie_error_reported);
            let playback_view_inner = playback_view_for_cookie.clone();
            manager_for_poll.cookies(
                "https://www.deezer.com/",
                None::<&webkit2gtk::gio::Cancellable>,
                move |result| {
                    check_in_flight.set(false);
                    match result {
                        Ok(cookies) => {
                            error_reported.set(false);
                            let arl = cookies.into_iter().find_map(|mut cookie| {
                                (cookie.name().as_deref() == Some("arl"))
                                    .then(|| cookie.value().map(|value| value.to_string()))
                                    .flatten()
                            });
                            if let Some(arl) = arl.filter(|value| !value.is_empty()) {
                                progress_for_cookie.borrow_mut().arl = Some(arl);
                                complete_login(
                                    &progress_for_cookie,
                                    &events_for_cookie,
                                    &window_for_cookie,
                                    &visible_for_cookie,
                                    &playback_view_inner,
                                );
                            }
                        }
                        Err(error) => {
                            if !error_reported.replace(true) {
                                let _ = events_for_cookie.send(EngineEvent::ActionResult {
                                    success: false,
                                    message: format!("Deezer oturum çerezleri okunamadı: {error}"),
                                    kind: "login_error".to_string(),
                                    track_id: 0,
                                    playlist_id: 0,
                                });
                            }
                        }
                    }
                },
            );
            webkit2gtk::glib::ControlFlow::Continue
        });
    }

    let window_for_commands = window.clone();
    let page_loaded_for_commands = Rc::clone(&page_loaded);
    let login_visible_for_commands = Arc::clone(&login_visible);
    let playback_view_for_commands = playback_view.clone();
    let pending_for_commands = Rc::clone(&pending_commands);
    let playback_ready_for_commands = Rc::clone(&playback_ready);
    webkit2gtk::glib::timeout_add_local(Duration::from_millis(100), move || {
        loop {
            match commands.try_recv() {
                Ok(true) => {
                    window_for_commands.set_skip_taskbar_hint(false);
                    window_for_commands.set_skip_pager_hint(false);
                    window_for_commands.show_all();
                    window_for_commands.present();
                    if !page_loaded_for_commands.replace(true) {
                        web_view.load_uri("https://www.deezer.com/login");
                    }
                }
                Ok(false) => {
                    window_for_commands.hide();
                    window_for_commands.set_skip_taskbar_hint(true);
                    window_for_commands.set_skip_pager_hint(true);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    gtk::main_quit();
                    return webkit2gtk::glib::ControlFlow::Break;
                }
            }
        }
        if let Ok(mut visible) = login_visible_for_commands.lock() {
            *visible = window_for_commands.is_visible();
        }

        // Bağlantı geri geldi: yüklenememiş API sayfası yeniden istenir.
        if reload_web.swap(false, Ordering::SeqCst)
            && (load_failed.replace(false) || !playback_ready_for_commands.get())
        {
            // Bekleyen eski istekler yeni sayfada çalıştırılmaz.
            pending_for_commands.borrow_mut().clear();
            playback_ready_for_commands.set(false);
            playback_view_for_commands.load_uri("https://www.deezer.com/");
        }

        if playback_ready_for_commands.get() {
            for payload in pending_for_commands.borrow_mut().drain(..) {
                playback_view_for_commands.run_javascript(
                    &format!("window.__nocturneHandleMessage({payload});"),
                    None::<&webkit2gtk::gio::Cancellable>,
                    |_| {},
                );
            }
        }
        loop {
            match playback_commands.try_recv() {
                Ok(payload) if playback_ready_for_commands.get() => {
                    playback_view_for_commands.run_javascript(
                        &format!("window.__nocturneHandleMessage({payload});"),
                        None::<&webkit2gtk::gio::Cancellable>,
                        |_| {},
                    );
                }
                Ok(payload) => pending_for_commands.borrow_mut().push_back(payload),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => break,
            }
        }
        webkit2gtk::glib::ControlFlow::Continue
    });

    gtk::main();
}

fn complete_login(
    progress: &Rc<RefCell<AuthProgress>>,
    events: &Sender<EngineEvent>,
    window: &gtk::Window,
    login_visible: &Arc<Mutex<bool>>,
    playback_view: &WebView,
) {
    let mut progress = progress.borrow_mut();
    if progress.completed {
        return;
    }
    let (Some(user_id), Some(arl)) = (progress.user_id, progress.arl.as_ref()) else {
        return;
    };

    if let Err(error) = persist_login_credentials(user_id, arl.clone()) {
        if !progress.save_error_reported {
            let _ = events.send(EngineEvent::ActionResult {
                success: false,
                message: error,
                kind: "login_error".to_string(),
                track_id: 0,
                playlist_id: 0,
            });
            progress.save_error_reported = true;
        }
        return;
    }

    eprintln!("[Nocturne] Deezer oturumu güvenli uygulama deposuna kaydedildi.");
    progress.completed = true;
    playback_view.reload();
    let _ = events.send(EngineEvent::UserId(user_id));
    let _ = events.send(EngineEvent::LoginWindowClosed);
    window.hide();
    window.set_skip_taskbar_hint(true);
    window.set_skip_pager_hint(true);
    if let Ok(mut visible) = login_visible.lock() {
        *visible = false;
    }
}
