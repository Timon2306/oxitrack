//! System tray icon: left click restores the window; right click opens menu;
//! closing the window minimizes to tray so presence/typing tracking keeps running.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use slint::ComponentHandle;
use slint::winit_030::{WinitWindowAccessor, winit};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::i18n::tr;
use crate::{AppWindow, notify, with_app};

const POLL: Duration = Duration::from_millis(120);
const ICON: &[u8] = include_bytes!("../icons/32x32.png");

static AVAILABLE: AtomicBool = AtomicBool::new(false);
static TOOLTIP: Mutex<String> = Mutex::new(String::new());

pub fn available() -> bool {
    AVAILABLE.load(Ordering::Relaxed)
}

pub fn set_tooltip(text: &str) {
    if let Ok(mut guard) = TOOLTIP.lock() {
        *guard = text.to_owned();
    }
}

fn mute_label(muted: bool) -> String {
    if muted {
        tr("Turn On Notifications")
    } else {
        tr("Turn Off Notifications")
    }
}

struct Tray {
    icon: TrayIcon,
    mute: MenuItem,
    label_muted: bool,
    tip: String,
}

impl Tray {
    fn new() -> Option<Self> {
        let image = image::load_from_memory(ICON).ok()?.into_rgba8();
        let (w, h) = image.dimensions();
        let icon = Icon::from_rgba(image.into_raw(), w, h).ok()?;
        let label_muted = notify::is_muted();
        let open = MenuItem::with_id("open", tr("Open Oxitrack"), true, None);
        let mute = MenuItem::with_id("mute", mute_label(label_muted), true, None);
        let quit = MenuItem::with_id("quit", tr("Quit"), true, None);
        let menu = Menu::new();
        menu.append_items(&[&open, &mute, &PredefinedMenuItem::separator(), &quit])
            .ok()?;
        let icon = TrayIconBuilder::new()
            .with_icon(icon)
            .with_tooltip("Oxitrack")
            .with_menu(Box::new(menu))
            .with_menu_on_left_click(false)
            .build()
            .ok()?;
        Some(Self {
            icon,
            mute,
            label_muted,
            tip: "Oxitrack".into(),
        })
    }

    fn sync(&mut self) {
        let muted = notify::is_muted();
        if muted != self.label_muted {
            self.label_muted = muted;
            self.mute.set_text(mute_label(muted));
        }
        let tip = TOOLTIP.lock().map(|t| t.clone()).unwrap_or_default();
        if !tip.is_empty() && tip != self.tip {
            let _ = self.icon.set_tooltip(Some(&tip));
            self.tip = tip;
        }
    }
}

#[cfg(not(target_os = "linux"))]
thread_local! {
    static TRAY: std::cell::RefCell<Option<Tray>> = const { std::cell::RefCell::new(None) };
}

#[cfg(target_os = "linux")]
const APPINDICATOR_LIBS: [&str; 2] = ["libayatana-appindicator3.so.1", "libappindicator3.so.1"];

#[cfg(target_os = "linux")]
fn library_loads(name: &str) -> bool {
    use std::ffi::CString;
    let Ok(name) = CString::new(name) else { return false };
    unsafe {
        let handle = libc::dlopen(name.as_ptr(), libc::RTLD_LAZY);
        if handle.is_null() {
            false
        } else {
            libc::dlclose(handle);
            true
        }
    }
}

#[cfg(target_os = "linux")]
fn appindicator_loads() -> bool {
    APPINDICATOR_LIBS.iter().any(|name| library_loads(name))
}

fn start_icon() {
    #[cfg(not(target_os = "linux"))]
    if let Some(tray) = Tray::new() {
        TRAY.with(|t| *t.borrow_mut() = Some(tray));
        AVAILABLE.store(true, Ordering::Relaxed);
    }
    #[cfg(target_os = "linux")]
    {
        if !appindicator_loads() {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tray".into())
            .stack_size(512 * 1024)
            .spawn(move || {
                if gtk::init().is_err() {
                    let _ = tx.send(false);
                    return;
                }
                let Some(mut tray) = Tray::new() else {
                    let _ = tx.send(false);
                    return;
                };
                let _ = tx.send(true);
                gtk::glib::timeout_add_local(Duration::from_millis(200), move || {
                    tray.sync();
                    gtk::glib::ControlFlow::Continue
                });
                gtk::main();
            });
        if spawned.is_ok() && rx.recv_timeout(Duration::from_secs(3)).unwrap_or(false) {
            AVAILABLE.store(true, Ordering::Relaxed);
        }
    }
}

fn sync_icon() {
    #[cfg(not(target_os = "linux"))]
    TRAY.with(|t| {
        if let Some(tray) = t.borrow_mut().as_mut() {
            tray.sync();
        }
    });
}

pub fn show_window(ui: &AppWindow) {
    let window = ui.window();
    let _ = ui.show();
    window.set_minimized(false);
    window.with_winit_window(|w| {
        w.set_visible(true);
        w.focus_window();
    });
    repaint_all(ui);
}

pub fn repaint_all(ui: &AppWindow) {
    ui.set_repaint_flip(!ui.get_repaint_flip());
    for delay in [60, 300] {
        let weak = ui.as_weak();
        slint::Timer::single_shot(Duration::from_millis(delay), move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_repaint_flip(!ui.get_repaint_flip());
            }
        });
    }
}

fn repaint_soon() {
    slint::Timer::single_shot(Duration::ZERO, || {
        if let Some(ui) = crate::ui() {
            repaint_all(&ui);
        }
    });
}

pub fn init(ui: &AppWindow) -> slint::Timer {
    start_icon();

    ui.window().on_close_requested(|| {
        let hide = with_app(|app| app.settings.minimize_to_tray).unwrap_or(true);
        if !hide || !available() {
            let _ = slint::quit_event_loop();
        }
        slint::CloseRequestResponse::HideWindow
    });

    ui.window().on_winit_window_event(|_, event| {
        match event {
            winit::event::WindowEvent::Focused(on) => {
                notify::set_focused(*on);
                if *on {
                    repaint_soon();
                }
            }
            winit::event::WindowEvent::Occluded(false) => repaint_soon(),
            _ => {}
        }
        slint::winit_030::EventResult::Propagate
    });

    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, POLL, move || {
        let Some(ui) = weak.upgrade() else { return };
        while let Ok(event) = TrayIconEvent::receiver().try_recv() {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(&ui);
            }
        }
        while let Ok(event) = MenuEvent::receiver().try_recv() {
            match event.id.0.as_str() {
                "open" => show_window(&ui),
                "mute" => {
                    let next = !notify::is_muted();
                    notify::set_muted(next);
                    with_app(|app| {
                        app.settings.notifications = !next;
                        app.settings.save(&app.config_dir);
                    });
                    ui.set_opt_notifications(!next);
                    sync_icon();
                }
                "quit" => {
                    let _ = slint::quit_event_loop();
                }
                _ => {}
            }
        }
        sync_icon();
    });
    timer
}
