//! Desktop notifications when a tracked user comes online.

use std::sync::atomic::{AtomicBool, Ordering};

static MUTED: AtomicBool = AtomicBool::new(false);
static FOCUSED: AtomicBool = AtomicBool::new(false);

pub fn set_muted(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
}

pub fn is_muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

pub fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
}

pub fn is_focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}

pub fn notify_online(title: &str, body: &str) {
    if is_muted() || is_focused() {
        return;
    }
    let title = title.to_owned();
    let body = body.to_owned();
    std::thread::spawn(move || {
        let _ = notify_rust::Notification::new()
            .summary(&title)
            .body(&body)
            .appname("Oxitrack")
            .show();
    });
}
