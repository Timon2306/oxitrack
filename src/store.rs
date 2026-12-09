//! Single SQLite database (`oxitrack.db`) for Telegram session state, tracked
//! targets, known chat names, and persistent online/typing activity logs.

use std::path::Path;
use std::sync::{Arc, Mutex};

use chrono::{Local, TimeZone};
use rusqlite::{Connection, OptionalExtension, params};

pub type Db = Arc<Mutex<Connection>>;

const SCHEMA_VERSION: i64 = 1;
const TYPING_MERGE_WINDOW_SECS: i64 = 12;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackedUser {
    pub user_id: i64,
    pub name: String,
    pub username: String,
    pub phone: String,
    pub photo_id: String,
    pub status_kind: String,
    pub status_at: i64,
    pub online_since: i64,
    pub last_seen: i64,
    pub notify_online: bool,
    pub added_at: i64,
    pub online_today_sec: i64,
    pub sessions_today: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityEntry {
    pub id: i64,
    pub user_id: i64,
    pub user_name: String,
    pub event_type: String,
    pub chat_id: i64,
    pub chat_title: String,
    pub duration_sec: i64,
    pub timestamp: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceTransition {
    pub user_id: i64,
    pub user_name: String,
    pub became_online: bool,
    pub became_offline: bool,
    pub duration_sec: i64,
    pub notify_online: bool,
    pub logged_event: Option<ActivityEntry>,
}

pub fn open(path: impl AsRef<Path>) -> rusqlite::Result<Db> {
    let path = path.as_ref();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let mut conn = match connect(path) {
        Ok(conn) if is_healthy(&conn) => conn,
        _ => {
            set_aside(path);
            connect(path)?
        }
    };
    migrate(&mut conn)?;
    Ok(Arc::new(Mutex::new(conn)))
}

fn connect(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "cache_size", -2048)?;
    Ok(conn)
}

fn is_healthy(conn: &Connection) -> bool {
    conn.query_row("PRAGMA quick_check", [], |row| row.get::<_, String>(0))
        .is_ok_and(|result| result == "ok")
}

fn set_aside(path: &Path) {
    if !path.exists() {
        return;
    }
    let damaged = path.with_extension("db.damaged");
    let _ = std::fs::rename(path, damaged);
    for suffix in ["-wal", "-shm"] {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        let _ = std::fs::remove_file(Path::new(&s));
    }
}

fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version >= SCHEMA_VERSION {
        return Ok(());
    }
    let tx = conn.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS dc_home (
            dc_id INTEGER NOT NULL,
            PRIMARY KEY (dc_id));
         CREATE TABLE IF NOT EXISTS dc_option (
            dc_id INTEGER NOT NULL,
            ipv4 TEXT NOT NULL,
            ipv6 TEXT NOT NULL,
            auth_key BLOB,
            PRIMARY KEY (dc_id));
         CREATE TABLE IF NOT EXISTS peer_info (
            peer_id INTEGER NOT NULL,
            hash INTEGER,
            subtype INTEGER,
            PRIMARY KEY (peer_id));
         CREATE TABLE IF NOT EXISTS update_state (
            pts INTEGER NOT NULL,
            qts INTEGER NOT NULL,
            date INTEGER NOT NULL,
            seq INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS channel_state (
            peer_id INTEGER NOT NULL,
            pts INTEGER NOT NULL,
            PRIMARY KEY (peer_id));

         CREATE TABLE IF NOT EXISTS known_peers (
            peer_id INTEGER PRIMARY KEY,
            title TEXT NOT NULL,
            username TEXT NOT NULL DEFAULT '',
            kind TEXT NOT NULL DEFAULT '');

         CREATE TABLE IF NOT EXISTS tracked_users (
            user_id INTEGER PRIMARY KEY,
            name TEXT NOT NULL,
            username TEXT NOT NULL DEFAULT '',
            phone TEXT NOT NULL DEFAULT '',
            photo_id TEXT NOT NULL DEFAULT '',
            status_kind TEXT NOT NULL DEFAULT 'unknown',
            status_at INTEGER NOT NULL DEFAULT 0,
            online_since INTEGER NOT NULL DEFAULT 0,
            last_seen INTEGER NOT NULL DEFAULT 0,
            notify_online INTEGER NOT NULL DEFAULT 1,
            added_at INTEGER NOT NULL);

         CREATE TABLE IF NOT EXISTS activity_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            user_id INTEGER NOT NULL,
            event_type TEXT NOT NULL,
            chat_id INTEGER NOT NULL DEFAULT 0,
            chat_title TEXT NOT NULL DEFAULT '',
            duration_sec INTEGER NOT NULL DEFAULT 0,
            timestamp INTEGER NOT NULL);

         CREATE INDEX IF NOT EXISTS idx_log_user_ts ON activity_log (user_id, timestamp DESC);
         CREATE INDEX IF NOT EXISTS idx_log_ts ON activity_log (timestamp DESC);",
    )?;
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))?;
    tx.commit()
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn start_of_today_unix(now: i64) -> i64 {
    let dt = Local
        .timestamp_opt(now, 0)
        .single()
        .unwrap_or_else(Local::now);
    dt.date_naive()
        .and_hms_opt(0, 0, 0)
        .and_then(|naive| Local.from_local_datetime(&naive).earliest())
        .map_or(now - (now % 86400), |t| t.timestamp())
}

pub fn remember_peer(
    conn: &Connection,
    peer_id: i64,
    title: &str,
    username: &str,
    kind: &str,
) -> rusqlite::Result<()> {
    if title.is_empty() {
        return Ok(());
    }
    conn.execute(
        "INSERT OR REPLACE INTO known_peers (peer_id, title, username, kind) VALUES (?1, ?2, ?3, ?4)",
        params![peer_id, title, username, kind],
    )?;
    Ok(())
}

pub fn peer_title(conn: &Connection, peer_id: i64) -> String {
    conn.query_row(
        "SELECT title FROM known_peers WHERE peer_id = ?1",
        [peer_id],
        |row| row.get::<_, String>(0),
    )
    .optional()
    .ok()
    .flatten()
    .unwrap_or_default()
}

pub fn add_tracked(
    conn: &Connection,
    user_id: i64,
    name: &str,
    username: &str,
    phone: &str,
    photo_id: &str,
    status_kind: &str,
    status_at: i64,
    now: i64,
) -> rusqlite::Result<bool> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT user_id FROM tracked_users WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_some() {
        conn.execute(
            "UPDATE tracked_users SET name = ?2, username = ?3, phone = ?4, photo_id = ?5 WHERE user_id = ?1",
            params![user_id, name, username, phone, photo_id],
        )?;
        return Ok(false);
    }
    let online_since = if status_kind == "online" { now } else { 0 };
    let last_seen = if status_kind == "offline" && status_at > 0 {
        status_at
    } else if status_kind == "online" {
        now
    } else {
        0
    };
    conn.execute(
        "INSERT INTO tracked_users
            (user_id, name, username, phone, photo_id, status_kind, status_at, online_since, last_seen, notify_online, added_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 1, ?10)",
        params![
            user_id,
            name,
            username,
            phone,
            photo_id,
            status_kind,
            status_at,
            online_since,
            last_seen,
            now
        ],
    )?;
    if status_kind == "online" {
        conn.execute(
            "INSERT INTO activity_log (user_id, event_type, chat_id, chat_title, duration_sec, timestamp)
             VALUES (?1, 'online', 0, '', 0, ?2)",
            params![user_id, now],
        )?;
    }
    Ok(true)
}

pub fn remove_tracked(conn: &Connection, user_id: i64, clear_logs: bool) -> rusqlite::Result<()> {
    conn.execute("DELETE FROM tracked_users WHERE user_id = ?1", [user_id])?;
    if clear_logs {
        conn.execute("DELETE FROM activity_log WHERE user_id = ?1", [user_id])?;
    }
    Ok(())
}

pub fn toggle_notify(conn: &Connection, user_id: i64) -> rusqlite::Result<bool> {
    let current: i64 = conn
        .query_row(
            "SELECT notify_online FROM tracked_users WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(1);
    let next = if current == 0 { 1 } else { 0 };
    conn.execute(
        "UPDATE tracked_users SET notify_online = ?2 WHERE user_id = ?1",
        params![user_id, next],
    )?;
    Ok(next != 0)
}

pub fn update_profile_meta(
    conn: &Connection,
    user_id: i64,
    name: &str,
    username: &str,
    photo_id: &str,
) -> rusqlite::Result<()> {
    conn.execute(
        "UPDATE tracked_users SET name = ?2, username = ?3, photo_id = ?4 WHERE user_id = ?1",
        params![user_id, name, username, photo_id],
    )?;
    Ok(())
}

pub fn list_tracked_ids(conn: &Connection) -> rusqlite::Result<Vec<i64>> {
    let mut stmt = conn.prepare("SELECT user_id FROM tracked_users ORDER BY added_at ASC")?;
    let ids = stmt
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<i64>>>()?;
    Ok(ids)
}

pub fn list_tracked(conn: &Connection, now: i64) -> rusqlite::Result<Vec<TrackedUser>> {
    let day_start = start_of_today_unix(now);
    let mut stmt = conn.prepare(
        "SELECT
            u.user_id, u.name, u.username, u.phone, u.photo_id,
            u.status_kind, u.status_at, u.online_since, u.last_seen,
            u.notify_online, u.added_at,
            COALESCE((
                SELECT SUM(duration_sec) FROM activity_log l
                WHERE l.user_id = u.user_id AND l.event_type = 'offline' AND l.timestamp >= ?1
            ), 0),
            COALESCE((
                SELECT COUNT(*) FROM activity_log l
                WHERE l.user_id = u.user_id AND l.event_type = 'online' AND l.timestamp >= ?1
            ), 0)
         FROM tracked_users u
         ORDER BY
            CASE WHEN u.status_kind = 'online' THEN 0 ELSE 1 END,
            u.last_seen DESC,
            u.added_at ASC",
    )?;
    let rows = stmt
        .query_map([day_start], |row| {
            let status_kind: String = row.get(5)?;
            let online_since: i64 = row.get(7)?;
            let closed_sec: i64 = row.get(11)?;
            let active_sec = if status_kind == "online" && online_since > 0 {
                let effective_start = online_since.max(day_start);
                (now - effective_start).max(0)
            } else {
                0
            };
            Ok(TrackedUser {
                user_id: row.get(0)?,
                name: row.get(1)?,
                username: row.get(2)?,
                phone: row.get(3)?,
                photo_id: row.get(4)?,
                status_kind,
                status_at: row.get(6)?,
                online_since,
                last_seen: row.get(8)?,
                notify_online: row.get::<_, i64>(9)? != 0,
                added_at: row.get(10)?,
                online_today_sec: closed_sec + active_sec,
                sessions_today: row.get(12)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn apply_presence(
    conn: &Connection,
    user_id: i64,
    new_kind: &str,
    status_at: i64,
    now: i64,
) -> rusqlite::Result<Option<PresenceTransition>> {
    let row = conn
        .query_row(
            "SELECT name, status_kind, online_since, last_seen, notify_online
             FROM tracked_users WHERE user_id = ?1",
            [user_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)? != 0,
                ))
            },
        )
        .optional()?;
    let Some((user_name, prev_kind, online_since, prev_last_seen, notify_online)) = row else {
        return Ok(None);
    };

    if new_kind == "online" {
        if prev_kind != "online" {
            conn.execute(
                "UPDATE tracked_users
                 SET status_kind = 'online', status_at = ?2, online_since = ?3, last_seen = ?3
                 WHERE user_id = ?1",
                params![user_id, status_at, now],
            )?;
            conn.execute(
                "INSERT INTO activity_log (user_id, event_type, chat_id, chat_title, duration_sec, timestamp)
                 VALUES (?1, 'online', 0, '', 0, ?2)",
                params![user_id, now],
            )?;
            let id = conn.last_insert_rowid();
            return Ok(Some(PresenceTransition {
                user_id,
                user_name: user_name.clone(),
                became_online: true,
                became_offline: false,
                duration_sec: 0,
                notify_online,
                logged_event: Some(ActivityEntry {
                    id,
                    user_id,
                    user_name,
                    event_type: "online".into(),
                    chat_id: 0,
                    chat_title: String::new(),
                    duration_sec: 0,
                    timestamp: now,
                }),
            }));
        }
        conn.execute(
            "UPDATE tracked_users SET status_at = ?2, last_seen = ?3 WHERE user_id = ?1",
            params![user_id, status_at, now],
        )?;
        return Ok(None);
    }

    // Going offline / hidden / recently
    let mut end_ts = if new_kind == "offline" && status_at > 0 && status_at <= now {
        status_at
    } else {
        now
    };

    if prev_kind == "online" && online_since > 0 {
        if end_ts < online_since {
            end_ts = now;
        }
        let duration = (end_ts - online_since).max(0);
        conn.execute(
            "UPDATE tracked_users
             SET status_kind = ?2, status_at = ?3, online_since = 0, last_seen = ?4
             WHERE user_id = ?1",
            params![user_id, new_kind, status_at, end_ts],
        )?;
        conn.execute(
            "INSERT INTO activity_log (user_id, event_type, chat_id, chat_title, duration_sec, timestamp)
             VALUES (?1, 'offline', 0, '', ?2, ?3)",
            params![user_id, duration, end_ts],
        )?;
        let id = conn.last_insert_rowid();
        return Ok(Some(PresenceTransition {
            user_id,
            user_name: user_name.clone(),
            became_online: false,
            became_offline: true,
            duration_sec: duration,
            notify_online,
            logged_event: Some(ActivityEntry {
                id,
                user_id,
                user_name,
                event_type: "offline".into(),
                chat_id: 0,
                chat_title: String::new(),
                duration_sec: duration,
                timestamp: end_ts,
            }),
        }));
    }

    let next_last_seen = if new_kind == "offline" && status_at > prev_last_seen {
        status_at
    } else {
        prev_last_seen
    };
    if prev_kind != new_kind || next_last_seen != prev_last_seen {
        conn.execute(
            "UPDATE tracked_users SET status_kind = ?2, status_at = ?3, last_seen = ?4 WHERE user_id = ?1",
            params![user_id, new_kind, status_at, next_last_seen],
        )?;
        return Ok(Some(PresenceTransition {
            user_id,
            user_name,
            became_online: false,
            became_offline: false,
            duration_sec: 0,
            notify_online,
            logged_event: None,
        }));
    }

    Ok(None)
}

/// Closes expired `"online"` states whose Telegram `expires` timestamp already passed
/// without a follow-up update.
pub fn expire_stale_online(conn: &Connection, now: i64) -> rusqlite::Result<Vec<PresenceTransition>> {
    let mut stmt = conn.prepare(
        "SELECT user_id, status_at FROM tracked_users
         WHERE status_kind = 'online' AND status_at > 0 AND status_at < ?1",
    )?;
    let stale = stmt
        .query_map([now - 5], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut transitions = Vec::new();
    for (uid, expires) in stale {
        if let Some(tr) = apply_presence(conn, uid, "offline", expires, now)? {
            transitions.push(tr);
        }
    }
    Ok(transitions)
}

/// Logs a typing / recording / uploading action if the user is tracked.
/// Coalesces continuous updates within [`TYPING_MERGE_WINDOW_SECS`] into one row
/// with accumulated duration (`duration_sec`), and avoids duplicating the user's
/// name as `chat_title` for direct messages (`chat_id == user_id`).
pub fn record_action(
    conn: &Connection,
    user_id: i64,
    action: &str,
    chat_id: i64,
    chat_title: &str,
    now: i64,
) -> rusqlite::Result<Option<(String, Option<ActivityEntry>)>> {
    let user_name: Option<String> = conn
        .query_row(
            "SELECT name FROM tracked_users WHERE user_id = ?1",
            [user_id],
            |row| row.get(0),
        )
        .optional()?;
    let Some(user_name) = user_name else {
        return Ok(None);
    };

    if action == "cancel" {
        let updated = finish_active_action(conn, user_id, chat_id, now)?;
        return Ok(Some((user_name, updated)));
    }

    // For DM (`chat_id == user_id`), keep chat_title empty so the UI doesn't print
    // the same user's name on both the left and right sides of the row.
    let resolved_title = if chat_id == user_id {
        String::new()
    } else if !chat_title.is_empty() {
        chat_title.to_owned()
    } else {
        let cached = peer_title(conn, chat_id);
        if cached.is_empty() {
            format!("Chat #{chat_id}")
        } else {
            cached
        }
    };

    let latest: Option<(i64, String, i64, i64, i64, String)> = conn
        .query_row(
            "SELECT id, event_type, chat_id, duration_sec, timestamp, chat_title
             FROM activity_log
             WHERE user_id = ?1
             ORDER BY timestamp DESC, id DESC LIMIT 1",
            [user_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;

    if let Some((row_id, prev_type, prev_chat, prev_dur, prev_ts, prev_title)) = latest
        && prev_type == action
        && prev_chat == chat_id
        && now >= prev_ts
        && (now - (prev_ts + prev_dur)) <= TYPING_MERGE_WINDOW_SECS
    {
        let new_dur = (now - prev_ts).max(1);
        conn.execute(
            "UPDATE activity_log SET duration_sec = ?2 WHERE id = ?1",
            params![row_id, new_dur],
        )?;
        return Ok(Some((
            user_name.clone(),
            Some(ActivityEntry {
                id: row_id,
                user_id,
                user_name,
                event_type: action.to_owned(),
                chat_id,
                chat_title: prev_title,
                duration_sec: new_dur,
                timestamp: prev_ts,
            }),
        )));
    }

    conn.execute(
        "INSERT INTO activity_log (user_id, event_type, chat_id, chat_title, duration_sec, timestamp)
         VALUES (?1, ?2, ?3, ?4, 0, ?5)",
        params![user_id, action, chat_id, resolved_title, now],
    )?;
    let id = conn.last_insert_rowid();
    Ok(Some((
        user_name.clone(),
        Some(ActivityEntry {
            id,
            user_id,
            user_name,
            event_type: action.to_owned(),
            chat_id,
            chat_title: resolved_title,
            duration_sec: 0,
            timestamp: now,
        }),
    )))
}

/// Finalizes the duration of an active typing/recording entry when the user
/// cancels or sends a message.
pub fn finish_active_action(
    conn: &Connection,
    user_id: i64,
    chat_id: i64,
    now: i64,
) -> rusqlite::Result<Option<ActivityEntry>> {
    let row: Option<(i64, String, String, i64, i64, String)> = conn
        .query_row(
            "SELECT l.id, COALESCE(u.name, CAST(l.user_id AS TEXT)), l.event_type, l.duration_sec, l.timestamp, l.chat_title
             FROM activity_log l
             LEFT JOIN tracked_users u ON u.user_id = l.user_id
             WHERE l.user_id = ?1 AND l.chat_id = ?2
               AND l.event_type NOT IN ('online', 'offline')
             ORDER BY l.timestamp DESC, l.id DESC LIMIT 1",
            params![user_id, chat_id],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((row_id, user_name, event_type, prev_dur, prev_ts, chat_title)) = row else {
        return Ok(None);
    };
    if now < prev_ts || (now - (prev_ts + prev_dur)) > TYPING_MERGE_WINDOW_SECS {
        return Ok(None);
    }
    let new_dur = (now - prev_ts).max(1);
    if new_dur == prev_dur {
        return Ok(None);
    }
    conn.execute(
        "UPDATE activity_log SET duration_sec = ?2 WHERE id = ?1",
        params![row_id, new_dur],
    )?;
    Ok(Some(ActivityEntry {
        id: row_id,
        user_id,
        user_name,
        event_type,
        chat_id,
        chat_title,
        duration_sec: new_dur,
        timestamp: prev_ts,
    }))
}

/// `filter_kind`: `"all"`, `"presence"` (`online`/`offline`), `"actions"` (typing/voice/etc.)
pub fn load_logs(
    conn: &Connection,
    filter_user_id: i64,
    filter_kind: &str,
    limit: usize,
) -> rusqlite::Result<Vec<ActivityEntry>> {
    let mut clauses = Vec::new();
    if filter_user_id != 0 {
        clauses.push(format!("l.user_id = {filter_user_id}"));
    }
    match filter_kind {
        "presence" => clauses.push("l.event_type IN ('online', 'offline')".to_owned()),
        "actions" => clauses.push("l.event_type NOT IN ('online', 'offline')".to_owned()),
        _ => {}
    }
    let where_sql = if clauses.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", clauses.join(" AND "))
    };
    let sql = format!(
        "SELECT l.id, l.user_id, COALESCE(u.name, CAST(l.user_id AS TEXT)),
                l.event_type, l.chat_id, l.chat_title, l.duration_sec, l.timestamp
         FROM activity_log l
         LEFT JOIN tracked_users u ON u.user_id = l.user_id
         {where_sql}
         ORDER BY l.timestamp DESC, l.id DESC
         LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map([limit as i64], |row| {
            Ok(ActivityEntry {
                id: row.get(0)?,
                user_id: row.get(1)?,
                user_name: row.get(2)?,
                event_type: row.get(3)?,
                chat_id: row.get(4)?,
                chat_title: row.get(5)?,
                duration_sec: row.get(6)?,
                timestamp: row.get(7)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(rows)
}

pub fn clear_logs(conn: &Connection, user_id: i64) -> rusqlite::Result<()> {
    if user_id == 0 {
        conn.execute("DELETE FROM activity_log", [])?;
    } else {
        conn.execute("DELETE FROM activity_log WHERE user_id = ?1", [user_id])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn
    }

    #[test]
    fn presence_transitions_and_duration() {
        let conn = mem_db();
        add_tracked(&conn, 100, "Alice", "alice", "", "", "offline", 900, 1000).unwrap();

        let tr = apply_presence(&conn, 100, "online", 1300, 1000).unwrap().unwrap();
        assert!(tr.became_online);
        assert_eq!(tr.logged_event.as_ref().unwrap().event_type, "online");

        // Duplicate online refreshes status_at without creating duplicate log row.
        assert!(apply_presence(&conn, 100, "online", 1350, 1050).unwrap().is_none());

        let tr_off = apply_presence(&conn, 100, "offline", 1180, 1185).unwrap().unwrap();
        assert!(tr_off.became_offline);
        assert_eq!(tr_off.duration_sec, 180);
        assert_eq!(tr_off.logged_event.as_ref().unwrap().event_type, "offline");

        let logs = load_logs(&conn, 100, "all", 50).unwrap();
        assert_eq!(logs.len(), 2);
        assert_eq!(logs[0].event_type, "offline");
        assert_eq!(logs[0].duration_sec, 180);
        assert_eq!(logs[1].event_type, "online");
    }

    #[test]
    fn typing_coalesces_duration_and_skips_dm_title() {
        let conn = mem_db();
        assert!(record_action(&conn, 999, "typing", 999, "", 100).unwrap().is_none());

        add_tracked(&conn, 100, "Alice", "alice", "", "", "online", 400, 100).unwrap();

        // Direct message typing leaves chat_title empty so the nick isn't duplicated.
        let (_, dm) = record_action(&conn, 100, "typing", 100, "", 105).unwrap().unwrap();
        assert_eq!(dm.unwrap().chat_title, "");

        // Group typing keeps group title and merges consecutive packets into duration.
        let (_, first) = record_action(&conn, 100, "typing", -100123, "Dev Chat", 125).unwrap().unwrap();
        assert_eq!(first.unwrap().duration_sec, 0);
        let (_, cont) = record_action(&conn, 100, "typing", -100123, "Dev Chat", 132).unwrap().unwrap();
        assert_eq!(cont.unwrap().duration_sec, 7);
        let (_, finished) = record_action(&conn, 100, "cancel", -100123, "Dev Chat", 137).unwrap().unwrap();
        assert_eq!(finished.unwrap().duration_sec, 12);

        // Separate burst after the window creates a new row.
        let (_, next_burst) = record_action(&conn, 100, "typing", -100123, "Dev Chat", 160).unwrap().unwrap();
        assert_eq!(next_burst.unwrap().duration_sec, 0);

        let logs = load_logs(&conn, 100, "actions", 50).unwrap();
        assert_eq!(logs.len(), 3);
        assert_eq!(logs[1].duration_sec, 12);
        assert_eq!(logs[2].chat_title, "");
    }
}
