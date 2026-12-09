//! Desktop notifications when a tracked user comes online.
//!
//! On Windows uses `tauri-winrt-notification` with a registered AppUserModelID
//! (`Oxitrack` + icon), circular avatar preview, and silent/sound control.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

static MUTED: AtomicBool = AtomicBool::new(false);
static SOUND: AtomicBool = AtomicBool::new(true);
static FOCUSED: AtomicBool = AtomicBool::new(false);
static AVATAR_DIR: OnceLock<PathBuf> = OnceLock::new();

pub fn init(cache_dir: &Path) {
    let _ = AVATAR_DIR.set(cache_dir.join("avatars"));
    #[cfg(windows)]
    win_identity::register();
}

pub fn set_muted(muted: bool) {
    MUTED.store(muted, Ordering::Relaxed);
}

pub fn is_muted() -> bool {
    MUTED.load(Ordering::Relaxed)
}

pub fn set_sound(on: bool) {
    SOUND.store(on, Ordering::Relaxed);
}

pub fn sound_enabled() -> bool {
    SOUND.load(Ordering::Relaxed)
}

pub fn set_focused(focused: bool) {
    FOCUSED.store(focused, Ordering::Relaxed);
}

pub fn is_focused() -> bool {
    FOCUSED.load(Ordering::Relaxed)
}

fn find_cached_avatar(user_id: i64) -> Option<PathBuf> {
    let dir = AVATAR_DIR.get()?;
    let prefix = format!("{user_id}_");
    std::fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .find(|p| {
            p.is_file()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with(&prefix))
        })
}

pub fn notify_online(user_id: i64, raw_name: &str, body: &str) {
    if is_muted() || is_focused() {
        return;
    }
    let clean = crate::text::normalize_display_name(raw_name);
    let title = if clean.is_empty() {
        raw_name.to_owned()
    } else {
        clean
    };
    let body = body.to_owned();
    let sound_on = sound_enabled();
    let avatar = find_cached_avatar(user_id);

    std::thread::spawn(move || present(&title, &body, sound_on, avatar.as_deref()));
}

fn present(title: &str, body: &str, sound_on: bool, avatar: Option<&Path>) {
    #[cfg(windows)]
    {
        use tauri_winrt_notification::{IconCrop, Sound, Toast};
        let mut toast = Toast::new(APP_USER_MODEL_ID)
            .title(title)
            .text1(body)
            .sound(if sound_on { Some(Sound::Default) } else { None });
        if let Some(path) = avatar {
            toast = toast.icon(path, IconCrop::Circular, "");
        }
        let _ = toast.show();
    }
    #[cfg(not(windows))]
    {
        let mut n = notify_rust::Notification::new();
        n.appname("Oxitrack").summary(title).body(body);
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if !sound_on {
                n.hint(notify_rust::Hint::SuppressSound(true));
            }
            if let Some(path) = avatar {
                n.icon(&path.to_string_lossy());
            }
        }
        #[cfg(target_os = "macos")]
        {
            let _ = avatar;
            if sound_on {
                n.sound_name("default");
            }
        }
        let _ = n.show();
    }
}

#[cfg(windows)]
const APP_USER_MODEL_ID: &str = "app.oxitrack.desktop";

#[cfg(windows)]
mod win_identity {
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
        RegCreateKeyExW, RegSetValueExW,
    };
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::core::{HSTRING, PCWSTR, w};

    const ICON: &[u8] = include_bytes!("../icons/128x128.png");

    fn wide(text: &str) -> Vec<u8> {
        text.encode_utf16()
            .chain(Some(0))
            .flat_map(|u| u.to_le_bytes())
            .collect()
    }

    fn icon_file() -> Option<std::path::PathBuf> {
        let dir = dirs::data_local_dir()?.join("oxitrack");
        let path = dir.join("toast-icon.png");
        if std::fs::read(&path).ok().as_deref() != Some(ICON) {
            std::fs::create_dir_all(&dir).ok()?;
            std::fs::write(&path, ICON).ok()?;
        }
        Some(path)
    }

    pub fn register() {
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(super::APP_USER_MODEL_ID));
            let mut key = HKEY::default();
            let path = HSTRING::from(format!(
                r"Software\Classes\AppUserModelId\{}",
                super::APP_USER_MODEL_ID
            ));
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &path,
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            )
            .is_err()
            {
                return;
            }
            let _ = RegSetValueExW(key, w!("DisplayName"), None, REG_SZ, Some(&wide("Oxitrack")));
            if let Some(icon) = icon_file() {
                let _ = RegSetValueExW(
                    key,
                    w!("IconUri"),
                    None,
                    REG_SZ,
                    Some(&wide(&icon.to_string_lossy())),
                );
            }
            let _ = RegCloseKey(key);
        }
    }
}
