//! Single running instance per user profile, waking the hidden/tray window on second launch.

use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use slint::ComponentHandle;

use crate::{AppWindow, tray};

const LOCK_FILE: &str = "oxitrack.single";
const PORT_FILE: &str = "oxitrack.port";
const MAGIC: &str = "oxitrack-show";

static HELD: Mutex<Option<(File, TcpListener)>> = Mutex::new(None);

pub enum Role {
    First,
    Second,
}

pub fn claim(dir: &Path) -> Role {
    let _ = std::fs::create_dir_all(dir);
    let Ok(lock) = OpenOptions::new().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE)) else {
        return Role::First;
    };
    match lock.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => {
            for _ in 0..30 {
                if ping(dir) {
                    return Role::Second;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            return Role::First;
        }
        Err(_) => return Role::First,
    }
    let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)) else {
        return Role::First;
    };
    if let Ok(addr) = listener.local_addr() {
        let _ = std::fs::write(dir.join(PORT_FILE), format!("{MAGIC} {}", addr.port()));
    }
    if let Ok(mut held) = HELD.lock() {
        *held = Some((lock, listener));
    }
    Role::First
}

fn ping(dir: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(dir.join(PORT_FILE)) else { return false };
    let Some(port) = text.strip_prefix(MAGIC).and_then(|p| p.trim().parse::<u16>().ok()) else {
        return false;
    };
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else { return false };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    if stream.write_all(MAGIC.as_bytes()).is_err() {
        return false;
    }
    let mut ack = [0u8; 2];
    stream.read_exact(&mut ack).is_ok()
}

pub fn listen(ui: &AppWindow) {
    let Some(listener) = HELD.lock().ok().and_then(|h| h.as_ref().and_then(|(_, l)| l.try_clone().ok())) else {
        return;
    };
    let weak = ui.as_weak();
    let _ = std::thread::Builder::new().name("single".into()).stack_size(256 * 1024).spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; MAGIC.len()];
            if stream.read_exact(&mut buf).is_ok() && buf == *MAGIC.as_bytes() {
                let _ = stream.write_all(b"ok");
                let _ = weak.upgrade_in_event_loop(|ui| tray::show_window(&ui));
            }
        }
    });
}
