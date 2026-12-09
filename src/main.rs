#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod autostart;
mod config;
mod error;
mod export;
mod i18n;
mod login;
mod notify;
mod proxy;
mod proxy_http;
mod proxy_ws;
mod session;
mod single;
mod store;
mod text;
mod tg;
mod tray;
mod updates;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone};
use slint::{Color, ComponentHandle, ModelRc, SharedPixelBuffer, SharedString, VecModel};

use config::AppSettings;
use error::UiError;
use i18n::tr;
use proxy::ProxyConfig;
use store::{ActivityEntry, TrackedUser};
use tg::{CandidateUser, Telegram, UiState};
use updates::{EventSink, TrackerEvent};

slint::include_modules!();

const QR_POLL: Duration = Duration::from_secs(5);
const TYPING_TTL: Duration = Duration::from_secs(6);

static TOKIO: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
static TG: OnceLock<Telegram> = OnceLock::new();

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static QR_TIMER: slint::Timer = slint::Timer::default();
    static RESEND_TIMER: slint::Timer = slint::Timer::default();
    static TICK_TIMER: slint::Timer = slint::Timer::default();
    static TOAST_TIMER: slint::Timer = slint::Timer::default();
    static RESEND_AT: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
    static RESEND_NEXT: RefCell<Option<String>> = const { RefCell::new(None) };
}

pub struct App {
    pub ui: AppWindow,
    pub config_dir: PathBuf,
    pub settings: AppSettings,
    pub selected_user_id: i64,
    pub log_filter_kind: String,
    pub tracked_filter: String,
    pub add_query: String,
    pub tracked: Vec<TrackedUser>,
    pub logs: Vec<ActivityEntry>,
    pub candidates: Vec<CandidateUser>,
    pub avatars: HashMap<i64, slint::Image>,
    pub loading_avatars: HashSet<i64>,
    pub active_typing: HashMap<i64, (String, Instant)>,
}

fn tokio() -> &'static tokio::runtime::Runtime {
    TOKIO.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

pub fn tg() -> &'static Telegram {
    TG.get().expect("telegram initialized")
}

pub fn with_app<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|slot| slot.borrow_mut().as_mut().map(f))
}

pub fn ui() -> Option<AppWindow> {
    with_app(|app| app.ui.clone_strong())
}

fn spawn_task<F, T>(fut: F, done: impl FnOnce(T) + 'static)
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let done = std::cell::Cell::new(Some(done));
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio().spawn(async move {
        let _ = tx.send(fut.await);
    });
    let _ = slint::spawn_local(async move {
        if let Ok(result) = rx.await
            && let Some(cb) = done.take()
        {
            cb(result);
        }
    });
}

fn app_dirs() -> (PathBuf, PathBuf, PathBuf) {
    if let Ok(home) = std::env::var("OXITRACK_HOME") {
        let root = PathBuf::from(home);
        return (root.join("config"), root.join("data"), root.join("cache"));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && dir.join("portable").is_file()
    {
        return (dir.join("config"), dir.join("data"), dir.join("cache"));
    }
    let cfg = dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("oxitrack");
    let data = dirs::data_local_dir()
        .unwrap_or_else(|| cfg.clone())
        .join("oxitrack");
    let cache = dirs::cache_dir()
        .unwrap_or_else(|| data.clone())
        .join("oxitrack");
    (cfg, data, cache)
}

fn main() {
    let (config_dir, data_dir, cache_dir) = app_dirs();
    if let single::Role::Second = single::claim(&config_dir) {
        return;
    }

    let settings = AppSettings::load(&config_dir);
    autostart::sync(settings.autostart);
    notify::init(&cache_dir);
    notify::set_muted(!settings.notifications);
    notify::set_sound(settings.notify_sound);

    let window = AppWindow::new().expect("create window");
    i18n::set_language(&settings.language);
    window.set_language_code(i18n::current().into());
    window.set_opt_autostart(settings.autostart);
    window.set_opt_minimize_tray(settings.minimize_to_tray);
    window.set_opt_notifications(settings.notifications);
    window.set_opt_notify_sound(settings.notify_sound);

    let telegram = Telegram::new(config_dir.clone(), data_dir, cache_dir);
    let _ = TG.set(telegram);
    sync_proxy_label(&window);

    let app = App {
        ui: window.clone_strong(),
        config_dir,
        settings: settings.clone(),
        selected_user_id: 0,
        log_filter_kind: "all".into(),
        tracked_filter: String::new(),
        add_query: String::new(),
        tracked: Vec::new(),
        logs: Vec::new(),
        candidates: Vec::new(),
        avatars: HashMap::new(),
        loading_avatars: HashSet::new(),
        active_typing: HashMap::new(),
    };
    APP.with(|slot| *slot.borrow_mut() = Some(app));

    wire_callbacks(&window);
    subscribe_events(&window);
    single::listen(&window);
    let _tray_timer = tray::init(&window);

    TICK_TIMER.with(|t| {
        t.start(slint::TimerMode::Repeated, Duration::from_secs(1), on_second_tick);
    });

    if !(settings.autostart && autostart::launched_by_system() && tray::available()) {
        window.show().expect("show window");
    }

    login_step(async { tg().state().await });
    slint::run_event_loop_until_quit().expect("event loop");
}

fn show_toast(msg: String) {
    let Some(w) = ui() else { return };
    w.set_toast_text(msg.into());
    TOAST_TIMER.with(|t| {
        t.start(slint::TimerMode::SingleShot, Duration::from_millis(3500), || {
            if let Some(w) = ui() {
                w.set_toast_text("".into());
            }
        });
    });
}

fn sync_proxy_label(window: &AppWindow) {
    let p = tg().proxy();
    let kind = if !p.enabled {
        "direct"
    } else if p.kind.is_empty() {
        "socks5"
    } else {
        p.kind.as_str()
    };
    window.set_proxy_kind(kind.into());
    window.set_proxy_host(p.host.into());
    window.set_proxy_port(if p.port == 0 {
        String::new().into()
    } else {
        p.port.to_string().into()
    });
    window.set_proxy_user(p.username.into());
    window.set_proxy_pass(p.password.into());
}

fn login_step(fut: impl std::future::Future<Output = Result<UiState, UiError>> + Send + 'static) {
    if let Some(w) = ui() {
        w.set_busy(true);
        w.set_auth_error("".into());
    }
    spawn_task(fut, |res| {
        if let Some(w) = ui() {
            w.set_busy(false);
        }
        apply_ui_state(res, true);
    });
}

fn apply_ui_state(res: Result<UiState, UiError>, report_err: bool) {
    let Some(w) = ui() else { return };
    match res {
        Err(err) => {
            if report_err {
                w.set_auth_error(err.message.into());
            }
        }
        Ok(state) => {
            if !matches!(state, UiState::NeedQr { .. }) {
                QR_TIMER.with(slint::Timer::stop);
            }
            if !matches!(state, UiState::NeedCode { .. }) {
                RESEND_TIMER.with(slint::Timer::stop);
            }
            match state {
                UiState::NeedKeys => w.set_stage("keys".into()),
                UiState::NeedPhone => w.set_stage("phone".into()),
                UiState::NeedCode { sent } => {
                    w.set_stage("code".into());
                    w.set_code_hint(code_hint_text(&sent).into());
                    RESEND_NEXT.with(|n| *n.borrow_mut() = sent.next.clone());
                    let wait = sent.timeout.unwrap_or(0).max(0) as u64;
                    RESEND_AT.with(|a| a.set(sent.next.as_ref().map(|_| Instant::now() + Duration::from_secs(wait))));
                    tick_resend();
                    RESEND_TIMER.with(|t| t.start(slint::TimerMode::Repeated, Duration::from_secs(1), tick_resend));
                }
                UiState::NeedQr { path, size } => {
                    w.set_stage("qr".into());
                    w.set_qr_path(path.into());
                    w.set_qr_size(size.max(1));
                    QR_TIMER.with(|t| {
                        if !t.running() {
                            t.start(slint::TimerMode::Repeated, QR_POLL, || {
                                if ui().is_some_and(|u| u.get_stage() != "qr") {
                                    QR_TIMER.with(slint::Timer::stop);
                                    return;
                                }
                                spawn_task(async { tg().qr_login().await }, |r| apply_ui_state(r, false));
                            });
                        }
                    });
                }
                UiState::NeedPassword { hint } => {
                    w.set_stage("password".into());
                    w.set_password_hint(hint.unwrap_or_default().into());
                }
                UiState::Ready { me } => {
                    w.set_stage("ready".into());
                    w.set_me_name(text::normalize_display_name(&me.name).into());
                    w.set_me_username(me.username.unwrap_or_default().into());
                    reload_from_db();
                    // Sync initial dialogs/contacts names & fresh tracked user statuses right away
                    spawn_task(
                        async {
                            let _ = tg().load_candidates().await;
                            if let Ok(handles) = tg().handles().await {
                                updates::refresh_all_tracked(&handles.client, &handles.session, &handles.db).await;
                            }
                        },
                        |_| reload_from_db(),
                    );
                }
            }
        }
    }
}

fn tick_resend() {
    let Some(w) = ui() else { return };
    let next = RESEND_NEXT.with(|n| n.borrow().clone());
    let at = RESEND_AT.with(|a| a.get());
    let (Some(next), Some(at)) = (next, at) else {
        w.set_resend_text("".into());
        RESEND_TIMER.with(slint::Timer::stop);
        return;
    };
    let left = at.saturating_duration_since(Instant::now()).as_secs();
    let label = match next.as_str() {
        "sms" => tr("Send code by SMS"),
        "call" => tr("Call me with the code"),
        _ => tr("Send code another way"),
    };
    if left > 0 {
        w.set_resend_text(format!("{label} ({}:{:02})", left / 60, left % 60).into());
        w.set_resend_ready(false);
    } else {
        w.set_resend_text(label.into());
        w.set_resend_ready(true);
        RESEND_TIMER.with(slint::Timer::stop);
    }
}

fn code_hint_text(sent: &login::CodeSent) -> String {
    match sent.via.as_str() {
        "app" => tr_fmt!("Code sent to your Telegram app ({}).", sent.phone),
        "call" => tr_fmt!("Telegram will call {}.", sent.phone),
        _ => tr_fmt!("Code sent by SMS to {}.", sent.phone),
    }
}

struct WindowSink {
    weak: slint::Weak<AppWindow>,
}

impl EventSink for WindowSink {
    fn send(&self, events: Vec<TrackerEvent>) -> bool {
        let weak = self.weak.clone();
        slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                handle_tracker_events(&w, events);
            }
        })
        .is_ok()
    }
}

fn subscribe_events(window: &AppWindow) {
    tg().ui.subscribe(Box::new(WindowSink {
        weak: window.as_weak(),
    }));
}

fn handle_tracker_events(window: &AppWindow, events: Vec<TrackerEvent>) {
    let mut need_reload = false;
    for ev in events {
        match ev {
            TrackerEvent::Connection { online } => {
                window.set_tg_connected(online);
            }
            TrackerEvent::PresenceChanged { .. } | TrackerEvent::PollTick => {
                need_reload = true;
            }
            TrackerEvent::Typing {
                user_id,
                chat_title,
                action,
                logged,
            } => {
                with_app(|app| {
                    if action == "cancel" {
                        app.active_typing.remove(&user_id);
                    } else {
                        let label = action_live_label(action, &chat_title);
                        app.active_typing
                            .insert(user_id, (label, Instant::now() + TYPING_TTL));
                    }
                });
                if logged.is_some() {
                    need_reload = true;
                } else {
                    refresh_tracked_model();
                }
            }
        }
    }
    if need_reload {
        reload_from_db();
    }
}

fn on_second_tick() {
    if ui().is_none_or(|w| w.get_stage() != "ready") {
        return;
    }
    let now = Instant::now();
    let expired = with_app(|app| {
        let before = app.active_typing.len();
        app.active_typing.retain(|_, (_, exp)| *exp > now);
        app.active_typing.len() != before || app.tracked.iter().any(|u| u.status_kind == "online")
    })
    .unwrap_or(false);
    if expired {
        refresh_tracked_model();
    }
}

fn reload_from_db() {
    spawn_task(
        async {
            let db = tg().db().await?;
            let now = store::now_unix();
            let (tracked, logs) = with_app_filter_params(&db, now)?;
            Ok::<_, UiError>((tracked, logs))
        },
        |res| {
            if let Ok((tracked, logs)) = res {
                with_app(|app| {
                    app.tracked = tracked;
                    app.logs = logs;
                });
                refresh_tracked_model();
                refresh_logs_model();
                request_missing_avatars();
            }
        },
    );
}

fn with_app_filter_params(
    db: &store::Db,
    now: i64,
) -> Result<(Vec<TrackedUser>, Vec<ActivityEntry>), UiError> {
    let conn = db.lock().map_err(|_| UiError::internal("db lock"))?;
    let tracked = store::list_tracked(&conn, now)?;
    // Reload unfiltered latest 500 entries and filter cheaply on UI thread
    let logs = store::load_logs(&conn, 0, "all", 500)?;
    Ok((tracked, logs))
}

fn request_missing_avatars() {
    let missing: Vec<(i64, String)> = with_app(|app| {
        app.tracked
            .iter()
            .filter(|u| {
                !u.photo_id.is_empty()
                    && !app.avatars.contains_key(&u.user_id)
                    && app.loading_avatars.insert(u.user_id)
            })
            .map(|u| (u.user_id, u.photo_id.clone()))
            .collect()
    })
    .unwrap_or_default();

    for (uid, pid) in missing {
        spawn_task(async move { tg().fetch_avatar(uid, &pid).await }, move |res| {
            if let Ok(path) = res
                && let Some(img) = load_avatar_image(&path)
            {
                with_app(|app| {
                    app.avatars.insert(uid, img);
                    app.loading_avatars.remove(&uid);
                });
                refresh_tracked_model();
            } else {
                with_app(|app| {
                    app.loading_avatars.remove(&uid);
                });
            }
        });
    }
}

fn load_avatar_image(path: &str) -> Option<slint::Image> {
    let dyn_img = image::open(path).ok()?;
    let small = dyn_img
        .resize_to_fill(80, 80, image::imageops::FilterType::Triangle)
        .to_rgba8();
    let buf = SharedPixelBuffer::clone_from_slice(small.as_raw(), small.width(), small.height());
    Some(slint::Image::from_rgba8(buf))
}

fn refresh_tracked_model() {
    let now = store::now_unix();
    let Some(w) = ui() else { return };
    with_app(|app| {
        let needle = app.tracked_filter.trim().to_lowercase();
        let online_cnt = app.tracked.iter().filter(|u| u.status_kind == "online").count();
        let total_cnt = app.tracked.len();
        w.set_summary_line(tr_fmt!("{} tracked · {} online", total_cnt, online_cnt).into());
        tray::set_tooltip(&format!("Oxitrack — {online_cnt}/{total_cnt}"));

        let items: Vec<TrackedItem> = app
            .tracked
            .iter()
            .filter(|u| {
                needle.is_empty()
                    || u.name.to_lowercase().contains(&needle)
                    || u.username.to_lowercase().contains(&needle)
                    || u.user_id.to_string().contains(&needle)
            })
            .map(|u| {
                let live_action = app
                    .active_typing
                    .get(&u.user_id)
                    .map(|(txt, _)| txt.clone())
                    .unwrap_or_default();
                let avatar = app.avatars.get(&u.user_id).cloned();
                let is_online = u.status_kind == "online";
                let active_dur = if is_online && u.online_since > 0 {
                    (now - u.online_since).max(0)
                } else {
                    0
                };
                let status_text = format_status(&u.status_kind, u.last_seen, active_dur);
                let today = if u.online_today_sec > 0 || u.sessions_today > 0 {
                    format!("{} · {}x", short_dur(u.online_today_sec), u.sessions_today)
                } else {
                    String::new()
                };
                let clean_name = text::normalize_display_name(&u.name);
                TrackedItem {
                    user_id: u.user_id.to_string().into(),
                    name: clean_name.clone().into(),
                    initials: text::initials(&u.name).into(),
                    username: u.username.clone().into(),
                    avatar: avatar.clone().unwrap_or_default(),
                    has_avatar: avatar.is_some(),
                    avatar_tint: avatar_color(u.user_id),
                    status_text: status_text.into(),
                    live_action: live_action.into(),
                    is_online,
                    is_hidden: matches!(u.status_kind.as_str(), "recently" | "week" | "month" | "hidden"),
                    online_today: today.into(),
                    notify: u.notify_online,
                    selected: app.selected_user_id == u.user_id,
                }
            })
            .collect();
        w.set_tracked_model(ModelRc::new(VecModel::from(items)));

        if app.selected_user_id == 0 {
            w.set_selected_user_title(tr("All Tracked Activity").into());
            w.set_selected_user_sub(tr_fmt!("Showing {} people", total_cnt).into());
            w.set_selected_has_avatar(false);
            w.set_selected_initials("".into());
            w.set_selected_tint(Color::from_rgb_u8(43, 82, 120));
            w.set_stat_status_value(tr_fmt!("{} online now", online_cnt).into());
            w.set_stat_status_online(online_cnt > 0);
            let total_today: i64 = app.tracked.iter().map(|u| u.online_today_sec).sum();
            let total_sessions: i64 = app.tracked.iter().map(|u| u.sessions_today).sum();
            w.set_stat_today_value(format!("{} · {}x", short_dur(total_today), total_sessions).into());
        } else if let Some(u) = app.tracked.iter().find(|u| u.user_id == app.selected_user_id) {
            let clean_name = text::normalize_display_name(&u.name);
            w.set_selected_user_title(clean_name.clone().into());
            let handle = if u.username.is_empty() {
                format!("ID {}", u.user_id)
            } else {
                format!("@{} · ID {}", u.username, u.user_id)
            };
            w.set_selected_user_sub(handle.into());
            let avatar = app.avatars.get(&u.user_id).cloned();
            w.set_selected_has_avatar(avatar.is_some());
            w.set_selected_avatar(avatar.unwrap_or_default());
            w.set_selected_initials(text::initials(&u.name).into());
            w.set_selected_tint(avatar_color(u.user_id));
            let is_online = u.status_kind == "online";
            let active_dur = if is_online && u.online_since > 0 {
                (now - u.online_since).max(0)
            } else {
                0
            };
            w.set_stat_status_value(format_status(&u.status_kind, u.last_seen, active_dur).into());
            w.set_stat_status_online(is_online);
            w.set_stat_today_value(format!("{} · {}x", short_dur(u.online_today_sec), u.sessions_today).into());
        }
    });
}

fn refresh_logs_model() {
    let Some(w) = ui() else { return };
    with_app(|app| {
        let filtered = filtered_logs_slice(app);
        w.set_stat_events_value(filtered.len().to_string().into());
        let items: Vec<LogItem> = filtered
            .into_iter()
            .map(|e| {
                let (label, color) = event_presentation(&e.event_type);
                let duration_text = if e.duration_sec > 0 {
                    if e.event_type == "offline" {
                        tr_fmt!("Online {}", short_dur(e.duration_sec))
                    } else {
                        short_dur(e.duration_sec)
                    }
                } else {
                    String::new()
                };
                let chat_title = if e.chat_id == 0 || e.chat_id == e.user_id {
                    String::new()
                } else {
                    text::normalize_display_name(&e.chat_title)
                };
                LogItem {
                    id: e.id.to_string().into(),
                    user_id: e.user_id.to_string().into(),
                    user_name: text::normalize_display_name(&e.user_name).into(),
                    event_type: e.event_type.clone().into(),
                    event_label: label.into(),
                    chat_title: chat_title.into(),
                    duration_text: duration_text.into(),
                    time_text: format_log_time(e.timestamp).into(),
                    badge_color: color,
                }
            })
            .collect();
        w.set_logs_model(ModelRc::new(VecModel::from(items)));
    });
}

fn filtered_logs_slice(app: &App) -> Vec<&ActivityEntry> {
    app.logs
        .iter()
        .filter(|e| app.selected_user_id == 0 || e.user_id == app.selected_user_id)
        .filter(|e| match app.log_filter_kind.as_str() {
            "presence" => e.event_type == "online" || e.event_type == "offline",
            "actions" => e.event_type != "online" && e.event_type != "offline",
            _ => true,
        })
        .collect()
}

fn refresh_candidates_model() {
    let Some(w) = ui() else { return };
    with_app(|app| {
        let tracked_ids: HashSet<i64> = app.tracked.iter().map(|u| u.user_id).collect();
        let q = app.add_query.trim().trim_start_matches('@').to_lowercase();
        let items: Vec<CandidateItem> = app
            .candidates
            .iter()
            .filter(|c| {
                q.is_empty()
                    || c.name.to_lowercase().contains(&q)
                    || c.username.to_lowercase().contains(&q)
                    || c.user_id.to_string().contains(&q)
            })
            .map(|c| CandidateItem {
                user_id: c.user_id.to_string().into(),
                name: text::normalize_display_name(&c.name).into(),
                initials: text::initials(&c.name).into(),
                username: c.username.clone().into(),
                status_text: format_status(&c.status_kind, c.status_at, 0).into(),
                source: c.source_label.clone().into(),
                already_tracked: tracked_ids.contains(&c.user_id),
                avatar_tint: avatar_color(c.user_id),
            })
            .collect();
        w.set_candidates_model(ModelRc::new(VecModel::from(items)));
    });
}

fn wire_callbacks(window: &AppWindow) {
    // Auth
    window.on_save_keys(|id_str, hash| {
        let Ok(id) = id_str.trim().parse::<i32>() else {
            if let Some(w) = ui() {
                w.set_auth_error(tr("api_id must be a positive number").into());
            }
            return;
        };
        let hash = hash.to_string();
        login_step(async move { tg().save_keys(id, &hash).await });
    });
    window.on_send_phone(|phone| {
        let phone = phone.to_string();
        login_step(async move { tg().request_code(&phone).await });
    });
    window.on_submit_code(|code| {
        let code = code.to_string();
        login_step(async move { tg().submit_code(&code).await });
    });
    window.on_resend_code(|| login_step(async { tg().resend_code().await }));
    window.on_qr_start(|| login_step(async { tg().qr_login().await }));
    window.on_submit_password(|pwd| {
        let pwd = pwd.to_string();
        login_step(async move { tg().submit_password(&pwd).await });
    });
    window.on_back_to_phone(|| login_step(async { tg().back_to_phone().await }));
    window.on_clear_keys(|| login_step(async { tg().clear_keys().await }));
    window.on_log_out(|| login_step(async { tg().log_out().await }));

    // Proxy & Bypass
    window.on_open_proxy(|| {
        if let Some(w) = ui() {
            sync_proxy_label(&w);
            w.set_proxy_status("".into());
            w.set_show_proxy_modal(true);
        }
    });
    window.on_test_proxy(|kind, host, port, user, pass| {
        let cfg = build_proxy_config(&kind, &host, &port, &user, &pass);
        if let Some(w) = ui() {
            w.set_proxy_status(tr("Testing connection...").into());
            w.set_proxy_status_ok(true);
        }
        spawn_task(async move { proxy::check(&cfg).await }, |res| {
            let Some(w) = ui() else { return };
            match res {
                Ok(dur) => {
                    w.set_proxy_status(tr_fmt!("Connected · {} ms", dur.as_millis()).into());
                    w.set_proxy_status_ok(true);
                }
                Err(err) => {
                    w.set_proxy_status(err.message.into());
                    w.set_proxy_status_ok(false);
                }
            }
        });
    });
    window.on_save_proxy(|kind, host, port, user, pass| {
        let cfg = build_proxy_config(&kind, &host, &port, &user, &pass);
        spawn_task(async move { tg().set_proxy(cfg).await }, |res| {
            let Some(w) = ui() else { return };
            match res {
                Ok(()) => {
                    sync_proxy_label(&w);
                    w.set_show_proxy_modal(false);
                    show_toast(tr("Proxy settings saved"));
                    if w.get_stage() != "ready" {
                        login_step(async { tg().state().await });
                    }
                }
                Err(err) => {
                    w.set_proxy_status(err.message.into());
                    w.set_proxy_status_ok(false);
                }
            }
        });
    });

    // Main Workspace
    window.on_select_user(|uid| {
        let uid: i64 = uid.parse().unwrap_or(0);
        with_app(|app| app.selected_user_id = uid);
        refresh_tracked_model();
        refresh_logs_model();
    });
    window.on_filter_tracked(|q| {
        with_app(|app| app.tracked_filter = q.to_string());
        refresh_tracked_model();
    });
    window.on_set_log_kind(|kind| {
        with_app(|app| app.log_filter_kind = kind.to_string());
        refresh_logs_model();
    });
    window.on_toggle_user_notify(|uid| {
        let Ok(uid) = uid.parse::<i64>() else { return };
        spawn_task(
            async move {
                let db = tg().db().await?;
                let conn = db.lock().map_err(|_| UiError::internal("db lock"))?;
                store::toggle_notify(&conn, uid)?;
                Ok::<_, UiError>(())
            },
            |_| reload_from_db(),
        );
    });
    window.on_remove_tracked(|uid| {
        let Ok(uid) = uid.parse::<i64>() else { return };
        spawn_task(
            async move {
                let db = tg().db().await?;
                let conn = db.lock().map_err(|_| UiError::internal("db lock"))?;
                store::remove_tracked(&conn, uid, false)?;
                Ok::<_, UiError>(())
            },
            move |_| {
                with_app(|app| {
                    if app.selected_user_id == uid {
                        app.selected_user_id = 0;
                    }
                });
                reload_from_db();
                refresh_candidates_model();
            },
        );
    });
    window.on_refresh_now(|| {
        show_toast(tr("Syncing statuses..."));
        spawn_task(
            async {
                let handles = tg().handles().await?;
                updates::refresh_all_tracked(&handles.client, &handles.session, &handles.db).await;
                Ok::<_, UiError>(())
            },
            |res| {
                reload_from_db();
                match res {
                    Ok(()) => show_toast(tr("Statuses updated")),
                    Err(e) => show_toast(e.message),
                }
            },
        );
    });
    window.on_export_csv(|| export_logs(true));
    window.on_export_json(|| export_logs(false));
    window.on_clear_logs(|| {
        let uid = with_app(|app| app.selected_user_id).unwrap_or(0);
        spawn_task(
            async move {
                let db = tg().db().await?;
                let conn = db.lock().map_err(|_| UiError::internal("db lock"))?;
                store::clear_logs(&conn, uid)?;
                Ok::<_, UiError>(())
            },
            |_| {
                reload_from_db();
                show_toast(tr("Log cleared"));
            },
        );
    });

    // Add Person Modal
    window.on_open_add_modal(|| {
        if let Some(w) = ui() {
            w.set_show_add_modal(true);
            w.set_add_status("".into());
        }
        let empty = with_app(|app| app.candidates.is_empty()).unwrap_or(true);
        if empty {
            load_candidates_async();
        } else {
            refresh_candidates_model();
        }
    });
    window.on_reload_candidates(|| load_candidates_async());
    window.on_search_candidates(|query| {
        let q = query.to_string();
        with_app(|app| app.add_query = q.clone());
        refresh_candidates_model();
        let trimmed = q.trim().to_owned();
        if trimmed.len() >= 2 {
            if let Some(w) = ui() {
                w.set_add_status(tr("Searching Telegram...").into());
            }
            spawn_task(async move { tg().find_user(&trimmed).await }, |res| {
                let Some(w) = ui() else { return };
                match res {
                    Ok(found) => {
                        let count = found.len();
                        with_app(|app| {
                            for cand in found {
                                if let Some(existing) = app.candidates.iter_mut().find(|c| c.user_id == cand.user_id) {
                                    *existing = cand;
                                } else {
                                    app.candidates.insert(0, cand);
                                }
                            }
                        });
                        w.set_add_status(if count == 0 {
                            tr("No matching users found")
                        } else {
                            tr_fmt!("Found {} match(es)", count)
                        }.into());
                        refresh_candidates_model();
                    }
                    Err(err) => {
                        w.set_add_status(err.message.into());
                    }
                }
            });
        }
    });
    window.on_track_candidate(|uid_str| {
        let Ok(uid) = uid_str.parse::<i64>() else { return };
        let cand = with_app(|app| app.candidates.iter().find(|c| c.user_id == uid).cloned()).flatten();
        let Some(cand) = cand else { return };
        spawn_task(
            async move {
                let db = tg().db().await?;
                let conn = db.lock().map_err(|_| UiError::internal("db lock"))?;
                let now = store::now_unix();
                store::add_tracked(
                    &conn,
                    cand.user_id,
                    &cand.name,
                    &cand.username,
                    &cand.phone,
                    &cand.photo_id,
                    &cand.status_kind,
                    cand.status_at,
                    now,
                )?;
                Ok::<_, UiError>(())
            },
            |_| {
                reload_from_db();
                refresh_candidates_model();
            },
        );
    });

    // Settings
    window.on_set_language(|code| {
        let code = code.to_string();
        i18n::set_language(&code);
        with_app(|app| {
            app.settings.language = code.clone();
            app.settings.save(&app.config_dir);
        });
        if let Some(w) = ui() {
            w.set_language_code(i18n::current().into());
        }
        refresh_tracked_model();
        refresh_logs_model();
        refresh_candidates_model();
    });
    window.on_set_autostart(|on| {
        autostart::set(on);
        with_app(|app| {
            app.settings.autostart = on;
            app.settings.save(&app.config_dir);
        });
    });
    window.on_set_minimize_tray(|on| {
        with_app(|app| {
            app.settings.minimize_to_tray = on;
            app.settings.save(&app.config_dir);
        });
    });
    window.on_set_notifications(|on| {
        notify::set_muted(!on);
        with_app(|app| {
            app.settings.notifications = on;
            app.settings.save(&app.config_dir);
        });
    });
    window.on_set_notify_sound(|on| {
        notify::set_sound(on);
        with_app(|app| {
            app.settings.notify_sound = on;
            app.settings.save(&app.config_dir);
        });
    });
    window.on_open_url(|url| open_external_url(&url));
    let weak = window.as_weak();
    window.on_latin_shortcut(move |text| {
        let Some(latin) = latin_shortcut(&text) else { return false };
        let weak = weak.clone();
        slint::Timer::single_shot(Duration::ZERO, move || {
            let Some(ui) = weak.upgrade() else { return };
            let text = SharedString::from(latin);
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text });
        });
        true
    });
}

fn latin_shortcut(text: &str) -> Option<&'static str> {
    Some(match text {
        "с" | "С" | "C" | "\u{3}" => "c",
        "ч" | "Ч" | "X" | "\u{18}" => "x",
        "м" | "М" | "V" | "\u{16}" => "v",
        "ф" | "Ф" | "A" | "\u{1}" => "a",
        "я" | "\u{1a}" => "z",
        "Я" => "Z",
        _ => return None,
    })
}

#[cfg(test)]
mod shortcut_tests {
    use super::latin_shortcut;

    #[test]
    fn maps_ctrl_shortcuts() {
        assert_eq!(latin_shortcut("м"), Some("v"));
        assert_eq!(latin_shortcut("\u{16}"), Some("v"));
        assert_eq!(latin_shortcut("V"), Some("v"));
        assert_eq!(latin_shortcut("с"), Some("c"));
        assert_eq!(latin_shortcut("v"), None);
    }
}

fn load_candidates_async() {
    if let Some(w) = ui() {
        w.set_add_status(tr("Loading chats and contacts...").into());
    }
    spawn_task(async { tg().load_candidates().await }, |res| {
        let Some(w) = ui() else { return };
        match res {
            Ok(list) => {
                let count = list.len();
                with_app(|app| app.candidates = list);
                w.set_add_status(tr_fmt!("Loaded {} people from chats & contacts", count).into());
                refresh_candidates_model();
            }
            Err(err) => w.set_add_status(err.message.into()),
        }
    });
}

fn export_logs(csv: bool) {
    let entries: Vec<ActivityEntry> = with_app(|app| {
        filtered_logs_slice(app).into_iter().cloned().collect()
    })
    .unwrap_or_default();
    let res = if csv {
        export::export_csv(&entries)
    } else {
        export::export_json(&entries)
    };
    match res {
        Ok(path) => {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("exported");
            show_toast(tr_fmt!("Saved to Downloads: {}", name));
        }
        Err(err) => show_toast(err.to_string()),
    }
}

fn build_proxy_config(kind: &str, host: &str, port: &str, user: &str, pass: &str) -> ProxyConfig {
    let enabled = kind != "direct";
    let port_num: u16 = port.trim().parse().unwrap_or(0);
    ProxyConfig {
        enabled,
        kind: if enabled { kind.to_owned() } else { "socks5".into() },
        host: host.trim().to_owned(),
        port: port_num,
        username: user.trim().to_owned(),
        password: pass.to_owned(),
    }
}

fn format_status(kind: &str, at: i64, active_online_sec: i64) -> String {
    match kind {
        "online" => {
            if active_online_sec > 0 {
                tr_fmt!("Online ({})", short_dur(active_online_sec))
            } else {
                tr("Online")
            }
        }
        "offline" => {
            if at > 0 {
                tr_fmt!("Last seen {}", format_short_time(at))
            } else {
                tr("Offline")
            }
        }
        "recently" => tr("Last seen recently"),
        "week" => tr("Last seen within a week"),
        "month" => tr("Last seen within a month"),
        "hidden" => tr("Last seen hidden"),
        _ => tr("Status unknown"),
    }
}

fn action_live_label(action: &str, chat_title: &str) -> String {
    let base = match action {
        "voice" => tr("recording voice"),
        "round" => tr("recording video note"),
        "video" => tr("sending video"),
        "photo" => tr("sending photo"),
        "file" => tr("sending file"),
        "sticker" => tr("choosing sticker"),
        _ => tr("typing"),
    };
    let clean_chat = text::normalize_display_name(chat_title);
    if clean_chat.is_empty() {
        format!("{base}...")
    } else {
        format!("{base} ({clean_chat})...")
    }
}

fn event_presentation(event_type: &str) -> (String, Color) {
    match event_type {
        "online" => (tr("Came online"), Color::from_rgb_u8(79, 174, 78)),
        "offline" => (tr("Went offline"), Color::from_rgb_u8(148, 163, 184)),
        "typing" => (tr("Typing"), Color::from_rgb_u8(234, 179, 8)),
        "voice" => (tr("Recording voice"), Color::from_rgb_u8(245, 158, 11)),
        "round" => (tr("Recording video message"), Color::from_rgb_u8(245, 158, 11)),
        "video" => (tr("Uploading video"), Color::from_rgb_u8(59, 130, 246)),
        "photo" => (tr("Uploading photo"), Color::from_rgb_u8(59, 130, 246)),
        "file" => (tr("Uploading file"), Color::from_rgb_u8(59, 130, 246)),
        "sticker" => (tr("Choosing sticker"), Color::from_rgb_u8(168, 85, 247)),
        _ => (tr("Active"), Color::from_rgb_u8(63, 169, 245)),
    }
}

fn short_dur(sec: i64) -> String {
    let sec = sec.max(0);
    if sec < 60 {
        format!("{sec}s")
    } else if sec < 3600 {
        format!("{}m {:02}s", sec / 60, sec % 60)
    } else {
        format!("{}h {}m", sec / 3600, (sec % 3600) / 60)
    }
}

fn format_short_time(ts: i64) -> String {
    Local
        .timestamp_opt(ts, 0)
        .single()
        .map_or_else(String::new, |d| d.format("%H:%M").to_string())
}

fn format_log_time(ts: i64) -> String {
    let Some(dt) = Local.timestamp_opt(ts, 0).single() else {
        return ts.to_string();
    };
    let today = Local::now().date_naive();
    if dt.date_naive() == today {
        dt.format("%H:%M:%S").to_string()
    } else {
        dt.format("%d.%m %H:%M").to_string()
    }
}

fn avatar_color(id: i64) -> Color {
    const PALETTE: [(u8, u8, u8); 7] = [
        (229, 83, 83),
        (230, 126, 34),
        (142, 68, 173),
        (46, 160, 67),
        (41, 128, 185),
        (22, 160, 133),
        (216, 27, 96),
    ];
    let (r, g, b) = PALETTE[(id.unsigned_abs() as usize) % PALETTE.len()];
    Color::from_rgb_u8(r, g, b)
}

fn open_external_url(url: &str) {
    #[cfg(target_os = "windows")]
    {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        use windows::core::PCWSTR;
        let url_w: Vec<u16> = url.encode_utf16().chain(std::iter::once(0)).collect();
        let op_w: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            ShellExecuteW(
                None,
                PCWSTR(op_w.as_ptr()),
                PCWSTR(url_w.as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}
