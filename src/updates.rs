//! Live Telegram update stream for presence (`UserStatus`) and typing actions,
//! plus a periodic batched `users.getUsers` check so expired online states become
//! offline accurately.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use grammers_client::sender::UpdatesConfiguration;
use grammers_client::update::Update;
use grammers_client::{Client, InvocationError, tl};
use grammers_session::Session;
use grammers_session::types::PeerId;
use grammers_session::updates::UpdatesLike;
use tokio::sync::mpsc;
use tokio::time::{interval, sleep, timeout};

use crate::i18n::tr;
use crate::notify;
use crate::session::SqliteSession;
use crate::store::{self, ActivityEntry, Db};

const BATCH_WINDOW: Duration = Duration::from_millis(40);
const MAX_BATCH: usize = 100;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
const POLL_INTERVAL: Duration = Duration::from_secs(45);

#[derive(Clone, Debug)]
pub enum TrackerEvent {
    Connection { online: bool },
    PresenceChanged { user_id: i64 },
    Typing {
        user_id: i64,
        chat_title: String,
        action: &'static str,
        logged: Option<ActivityEntry>,
    },
    PollTick,
}

pub trait EventSink: Send + Sync {
    fn send(&self, events: Vec<TrackerEvent>) -> bool;
}

#[derive(Default)]
pub struct UiSink {
    channel: Mutex<Option<Box<dyn EventSink>>>,
}

impl UiSink {
    pub fn subscribe(&self, sink: Box<dyn EventSink>) {
        if let Ok(mut guard) = self.channel.lock() {
            *guard = Some(sink);
        }
    }

    pub fn send(&self, events: Vec<TrackerEvent>) {
        if events.is_empty() {
            return;
        }
        let Ok(mut guard) = self.channel.lock() else { return };
        if let Some(sink) = guard.as_ref()
            && !sink.send(events)
        {
            *guard = None;
        }
    }
}

pub fn presence_parts(status: &tl::enums::UserStatus) -> (&'static str, i64) {
    use tl::enums::UserStatus;
    match status {
        UserStatus::Online(o) => ("online", i64::from(o.expires)),
        UserStatus::Offline(o) => ("offline", i64::from(o.was_online)),
        UserStatus::Recently(_) => ("recently", 0),
        UserStatus::LastWeek(_) => ("week", 0),
        UserStatus::LastMonth(_) => ("month", 0),
        UserStatus::Empty => ("hidden", 0),
    }
}

pub fn dialog_id(peer: PeerId) -> i64 {
    peer.bot_api_dialog_id().unwrap_or(0)
}

fn typing_action(action: &tl::enums::SendMessageAction) -> &'static str {
    use tl::enums::SendMessageAction as A;
    match action {
        A::SendMessageTypingAction => "typing",
        A::SendMessageCancelAction => "cancel",
        A::SendMessageRecordAudioAction | A::SendMessageUploadAudioAction(_) => "voice",
        A::SendMessageRecordRoundAction | A::SendMessageUploadRoundAction(_) => "round",
        A::SendMessageRecordVideoAction | A::SendMessageUploadVideoAction(_) => "video",
        A::SendMessageUploadPhotoAction(_) => "photo",
        A::SendMessageUploadDocumentAction(_) => "file",
        A::SendMessageChooseStickerAction => "sticker",
        A::SendMessageGamePlayAction => "game",
        A::SendMessageGeoLocationAction => "location",
        _ => "typing",
    }
}

pub async fn run(
    client: Client,
    receiver: mpsc::Receiver<UpdatesLike>,
    session: Arc<SqliteSession>,
    db: Db,
    ui: Arc<UiSink>,
) {
    let configuration = UpdatesConfiguration { catch_up: false };
    let mut stream = match client.stream_updates(receiver, configuration).await {
        Ok(stream) => stream,
        Err(_) => {
            ui.send(vec![TrackerEvent::Connection { online: false }]);
            return;
        }
    };

    // Spawn periodic refresh of tracked users + expiry sweeps.
    let poll_client = client.clone();
    let poll_session = Arc::clone(&session);
    let poll_db = Arc::clone(&db);
    let poll_ui = Arc::clone(&ui);
    let poller = tokio::spawn(async move {
        let mut ticker = interval(POLL_INTERVAL);
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let changed = refresh_all_tracked(&poll_client, &poll_session, &poll_db).await;
            let mut batch = Vec::new();
            if changed {
                batch.push(TrackerEvent::PollTick);
            }
            poll_ui.send(batch);
        }
    });

    let mut online = true;
    let mut backoff = Duration::from_secs(1);
    loop {
        let first = match stream.next().await {
            Ok(update) => update,
            Err(InvocationError::Dropped(_)) => break,
            Err(_) => {
                if online {
                    online = false;
                    ui.send(vec![TrackerEvent::Connection { online: false }]);
                }
                sleep(backoff).await;
                backoff = (backoff * 2).min(MAX_BACKOFF);
                continue;
            }
        };
        backoff = Duration::from_secs(1);

        let mut events = Vec::new();
        if !online {
            online = true;
            events.push(TrackerEvent::Connection { online: true });
        }
        if let Some(ev) = apply(&db, first) {
            events.push(ev);
        }
        while events.len() < MAX_BATCH {
            match timeout(BATCH_WINDOW, stream.next()).await {
                Ok(Ok(update)) => {
                    if let Some(ev) = apply(&db, update) {
                        events.push(ev);
                    }
                }
                _ => break,
            }
        }
        ui.send(events);
    }

    poller.abort();
}

pub async fn refresh_all_tracked(client: &Client, session: &SqliteSession, db: &Db) -> bool {
    let now = store::now_unix();
    let ids = match db.lock() {
        Ok(conn) => store::list_tracked_ids(&conn).unwrap_or_default(),
        Err(_) => return false,
    };
    let mut any_changed = false;

    if let Ok(conn) = db.lock()
        && let Ok(expired) = store::expire_stale_online(&conn, now)
        && !expired.is_empty()
    {
        any_changed = true;
    }

    if ids.is_empty() {
        return any_changed;
    }

    let mut refs = Vec::with_capacity(ids.len());
    for uid in ids {
        if let Some(pid) = PeerId::user(uid)
            && let Ok(Some(pref)) = session.peer_ref(pid).await
        {
            refs.push((&pref).into());
        }
    }
    if refs.is_empty() {
        return any_changed;
    }

    for chunk in refs.chunks(100) {
        let request = tl::functions::users::GetUsers { id: chunk.to_vec() };
        let Ok(users) = client.invoke(&request).await else { continue };
        let now = store::now_unix();
        let Ok(conn) = db.lock() else { continue };
        for user in users {
            let tl::enums::User::User(u) = user else { continue };
            let (kind, at) = presence_parts(u.status.as_ref().unwrap_or(&tl::enums::UserStatus::Empty));
            let name = full_name(u.first_name.as_deref(), u.last_name.as_deref(), u.id);
            let username = u.username.as_deref().unwrap_or("");
            let photo_id = match &u.photo {
                Some(tl::enums::UserProfilePhoto::Photo(p)) => p.photo_id.to_string(),
                _ => String::new(),
            };
            let _ = store::update_profile_meta(&conn, u.id, &name, username, &photo_id);
            if let Ok(Some(transition)) = store::apply_presence(&conn, u.id, kind, at, now) {
                any_changed = true;
                if transition.became_online && transition.notify_online {
                    notify::notify_online(transition.user_id, &transition.user_name, &tr("Came online"));
                }
            }
        }
    }

    any_changed
}

pub fn full_name(first: Option<&str>, last: Option<&str>, id: i64) -> String {
    let joined = [first, last]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if joined.is_empty() {
        format!("ID {id}")
    } else {
        joined
    }
}

fn apply(db: &Db, update: Update) -> Option<TrackerEvent> {
    let now = store::now_unix();
    match update {
        Update::NewMessage(message) => {
            let conn = db.lock().ok()?;
            let pid = if let Some(peer) = message.peer() {
                let pid = dialog_id(peer.id());
                let title = match peer {
                    grammers_client::peer::Peer::User(u) => u.full_name(),
                    other => other.name().unwrap_or_default().to_owned(),
                };
                let uname = peer.username().unwrap_or_default();
                let kind = match peer {
                    grammers_client::peer::Peer::User(_) => "user",
                    grammers_client::peer::Peer::Group(_) => "group",
                    grammers_client::peer::Peer::Channel(_) => "channel",
                    _ => "other",
                };
                let _ = store::remember_peer(&conn, pid, &title, uname, kind);
                pid
            } else {
                0
            };
            if !message.outgoing()
                && let Some(sender_pid) = message.sender_id()
            {
                let sender_uid = dialog_id(sender_pid);
                if let Ok(Some(entry)) = store::finish_active_action(&conn, sender_uid, pid, now) {
                    return Some(TrackerEvent::Typing {
                        user_id: sender_uid,
                        chat_title: String::new(),
                        action: "cancel",
                        logged: Some(entry),
                    });
                }
            }
            None
        }
        Update::Raw(raw) => raw_event(db, raw.raw, now),
        _ => None,
    }
}

fn raw_event(db: &Db, update: tl::enums::Update, now: i64) -> Option<TrackerEvent> {
    use tl::enums::Update as U;
    match update {
        U::UserStatus(status) => {
            let user_id = status.user_id;
            let (kind, at) = presence_parts(&status.status);
            let conn = db.lock().ok()?;
            let transition = store::apply_presence(&conn, user_id, kind, at, now).ok()??;
            if transition.became_online && transition.notify_online {
                notify::notify_online(transition.user_id, &transition.user_name, &tr("Came online"));
            }
            Some(TrackerEvent::PresenceChanged { user_id })
        }
        U::UserTyping(t) if t.top_msg_id.is_none() => {
            let user_id = t.user_id;
            let action = typing_action(&t.action);
            let conn = db.lock().ok()?;
            let (_name, logged) = store::record_action(&conn, user_id, action, user_id, "", now).ok()??;
            Some(TrackerEvent::Typing {
                user_id,
                chat_title: String::new(),
                action,
                logged,
            })
        }
        U::ChatUserTyping(t) => {
            let chat_id = dialog_id(PeerId::chat(t.chat_id)?);
            let user_id = dialog_id(PeerId::from(t.from_id));
            let action = typing_action(&t.action);
            let conn = db.lock().ok()?;
            let chat_title = store::peer_title(&conn, chat_id);
            let (_, logged) = store::record_action(&conn, user_id, action, chat_id, &chat_title, now).ok()??;
            let resolved_chat = logged.as_ref().map(|e| e.chat_title.clone()).unwrap_or(chat_title);
            Some(TrackerEvent::Typing {
                user_id,
                chat_title: resolved_chat,
                action,
                logged,
            })
        }
        U::ChannelUserTyping(t) if t.top_msg_id.is_none() => {
            let chat_id = dialog_id(PeerId::channel(t.channel_id)?);
            let user_id = dialog_id(PeerId::from(t.from_id));
            let action = typing_action(&t.action);
            let conn = db.lock().ok()?;
            let chat_title = store::peer_title(&conn, chat_id);
            let (_, logged) = store::record_action(&conn, user_id, action, chat_id, &chat_title, now).ok()??;
            let resolved_chat = logged.as_ref().map(|e| e.chat_title.clone()).unwrap_or(chat_title);
            Some(TrackerEvent::Typing {
                user_id,
                chat_title: resolved_chat,
                action,
                logged,
            })
        }
        _ => None,
    }
}
