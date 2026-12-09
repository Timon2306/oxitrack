//! Telegram client lifecycle, login stages, proxy handling, user discovery
//! (dialogs, contacts, `@username`, cached user ID), and small avatar caching.

use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use grammers_client::client::PasswordToken;
use grammers_client::media::Downloadable;
use grammers_client::peer::Peer;
use grammers_client::sender::{AutoSleep, ConnectionParams, SenderPool};
use grammers_client::{Client, SignInError, tl};
use grammers_session::Session;
use grammers_session::types::{PeerId, PeerInfo};
use grammers_session::updates::UpdatesLike;
use tokio::sync::{Mutex, Semaphore, mpsc};
use tokio::task::JoinHandle;

use crate::config::{self, ApiKeys};
use crate::error::UiError;
use crate::login::{self, CodeSent};
use crate::proxy::{self, ProxyConfig};
use crate::session::SqliteSession;
use crate::store::{self, Db};
use crate::updates::{self, UiSink};

const DB_FILE: &str = "oxitrack.db";
const LOCK_FILE: &str = "oxitrack.lock";
const LOGOUT_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug)]
pub struct Me {
    pub id: i64,
    pub name: String,
    pub username: Option<String>,
}

#[derive(Clone, Debug)]
pub enum UiState {
    NeedKeys,
    NeedPhone,
    NeedCode { sent: CodeSent },
    NeedQr { path: String, size: i32 },
    NeedPassword { hint: Option<String> },
    Ready { me: Me },
}

#[derive(Clone, Debug)]
pub struct CandidateUser {
    pub user_id: i64,
    pub name: String,
    pub username: String,
    pub phone: String,
    pub photo_id: String,
    pub status_kind: String,
    pub status_at: i64,
    pub source_label: String,
}

enum Login {
    Idle,
    CodeSent { hash: String, sent: CodeSent },
    Qr { url: String },
    PasswordNeeded(PasswordToken),
}

struct Connection {
    client: Client,
    session: Arc<SqliteSession>,
    db: Db,
    pool_task: JoinHandle<()>,
    updates: Option<mpsc::Receiver<UpdatesLike>>,
    update_task: Option<JoinHandle<()>>,
    me: Option<Me>,
}

struct Inner {
    keys: Option<ApiKeys>,
    connection: Option<Connection>,
    login: Login,
}

pub struct Handles {
    pub client: Client,
    pub session: Arc<SqliteSession>,
    pub db: Db,
}

pub struct Telegram {
    config_dir: PathBuf,
    data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub downloads: Semaphore,
    inner: Mutex<Inner>,
    pub ui: Arc<UiSink>,
    instance_lock: std::sync::Mutex<Option<std::fs::File>>,
    proxy: std::sync::Mutex<ProxyConfig>,
}

struct AvatarSource {
    location: tl::enums::InputFileLocation,
}

impl Downloadable for AvatarSource {
    fn to_raw_input_location(&self) -> Option<tl::enums::InputFileLocation> {
        Some(self.location.clone())
    }
}

impl Telegram {
    pub fn new(config_dir: PathBuf, data_dir: PathBuf, cache_dir: PathBuf) -> Self {
        let keys = config::load_keys(&config_dir);
        let proxy = proxy::load(&config_dir).unwrap_or_default();
        Self {
            config_dir,
            data_dir,
            cache_dir,
            downloads: Semaphore::new(4),
            inner: Mutex::new(Inner {
                keys,
                connection: None,
                login: Login::Idle,
            }),
            ui: Arc::new(UiSink::default()),
            instance_lock: std::sync::Mutex::new(None),
            proxy: std::sync::Mutex::new(proxy),
        }
    }

    pub fn proxy(&self) -> ProxyConfig {
        self.proxy.lock().map(|p| p.clone()).unwrap_or_default()
    }

    pub async fn set_proxy(&self, config: ProxyConfig) -> Result<(), UiError> {
        config.validate()?;
        proxy::save(&self.config_dir, &config)?;
        if let Ok(mut current) = self.proxy.lock() {
            *current = config;
        }
        let mut inner = self.inner.lock().await;
        self.disconnect(&mut inner).await;
        Ok(())
    }

    pub async fn state(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.current(&mut inner).await
    }

    pub async fn handles(&self) -> Result<Handles, UiError> {
        let mut inner = self.inner.lock().await;
        let connection = self.connect(&mut inner)?;
        if connection.me.is_none() {
            return Err(UiError::new("NOT_AUTHORIZED", "not signed in"));
        }
        Ok(Handles {
            client: connection.client.clone(),
            session: Arc::clone(&connection.session),
            db: Arc::clone(&connection.db),
        })
    }

    pub async fn db(&self) -> Result<Db, UiError> {
        let mut inner = self.inner.lock().await;
        if let Some(conn) = &inner.connection {
            return Ok(Arc::clone(&conn.db));
        }
        let (db, _) = self.open_session()?;
        drop(db);
        let conn = self.connect(&mut inner)?;
        Ok(Arc::clone(&conn.db))
    }

    pub async fn save_keys(&self, api_id: i32, api_hash: &str) -> Result<UiState, UiError> {
        let keys = ApiKeys::parse(api_id, api_hash)
            .ok_or_else(|| UiError::new("KEYS_INVALID", "malformed api_id or api_hash"))?;
        let mut inner = self.inner.lock().await;
        if inner.keys.as_ref() == Some(&keys) {
            return self.current(&mut inner).await;
        }
        self.forget_account(&mut inner).await?;
        config::save_keys(&self.config_dir, &keys)?;
        inner.keys = Some(keys);
        self.current(&mut inner).await
    }

    pub async fn clear_keys(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        self.forget_account(&mut inner).await?;
        config::clear_keys(&self.config_dir)?;
        inner.keys = None;
        Ok(UiState::NeedKeys)
    }

    pub async fn request_code(&self, phone: &str) -> Result<UiState, UiError> {
        let phone: String = phone.chars().filter(|c| c.is_ascii_digit() || *c == '+').collect();
        if phone.trim_start_matches('+').len() < 5 {
            return Err(UiError::new("PHONE_NUMBER_INVALID", "phone number too short"));
        }
        let mut inner = self.inner.lock().await;
        let (api_id, api_hash) = match &inner.keys {
            Some(keys) => (keys.api_id, keys.api_hash.clone()),
            None => return Ok(UiState::NeedKeys),
        };
        let connection = self.connect(&mut inner)?;
        let (client, session) = (connection.client.clone(), Arc::clone(&connection.session));
        let (hash, sent) = login::send_code(&client, &session, &phone, api_id, &api_hash).await?;
        inner.login = Login::CodeSent { hash, sent: sent.clone() };
        Ok(UiState::NeedCode { sent })
    }

    pub async fn resend_code(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let Login::CodeSent { hash, sent } = &inner.login else {
            return Err(wrong_stage());
        };
        let (hash, phone) = (hash.clone(), sent.phone.clone());
        let client = self.connect(&mut inner)?.client.clone();
        let (hash, sent) = login::resend_code(&client, &phone, &hash).await?;
        inner.login = Login::CodeSent { hash, sent: sent.clone() };
        Ok(UiState::NeedCode { sent })
    }

    pub async fn qr_login(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let (api_id, api_hash) = match &inner.keys {
            Some(keys) => (keys.api_id, keys.api_hash.clone()),
            None => return Ok(UiState::NeedKeys),
        };
        if matches!(inner.login, Login::PasswordNeeded(_)) {
            return self.current(&mut inner).await;
        }
        let connection = self.connect(&mut inner)?;
        let (client, session) = (connection.client.clone(), Arc::clone(&connection.session));
        match login::qr(&client, &session, api_id, &api_hash).await? {
            login::Qr::Show { url } => {
                inner.login = Login::Qr { url };
                self.current(&mut inner).await
            }
            login::Qr::Done(login::Signed::In) => {
                inner.login = Login::Idle;
                self.current(&mut inner).await
            }
            login::Qr::Done(login::Signed::Password(token)) => {
                let hint = token.hint().map(str::to_owned);
                inner.login = Login::PasswordNeeded(token);
                Ok(UiState::NeedPassword { hint })
            }
        }
    }

    pub async fn submit_code(&self, code: &str) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let Login::CodeSent { hash, sent } = std::mem::replace(&mut inner.login, Login::Idle) else {
            return Err(wrong_stage());
        };
        let connection = self.connect(&mut inner)?;
        let (client, session) = (connection.client.clone(), Arc::clone(&connection.session));
        match login::sign_in(&client, &session, &sent.phone, &hash, code.trim()).await {
            Ok(login::Signed::In) => self.current(&mut inner).await,
            Ok(login::Signed::Password(token)) => {
                let hint = token.hint().map(str::to_owned);
                inner.login = Login::PasswordNeeded(token);
                Ok(UiState::NeedPassword { hint })
            }
            Err(err) => {
                inner.login = Login::CodeSent { hash, sent };
                Err(err)
            }
        }
    }

    pub async fn submit_password(&self, password: &str) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        let Login::PasswordNeeded(token) = std::mem::replace(&mut inner.login, Login::Idle) else {
            return Err(wrong_stage());
        };
        let client = self.connect(&mut inner)?.client.clone();
        match client.check_password(token, password.as_bytes()).await {
            Ok(_) => self.current(&mut inner).await,
            Err(SignInError::InvalidPassword(again)) => {
                inner.login = Login::PasswordNeeded(again);
                Err(UiError::new("PASSWORD_INVALID", "invalid password"))
            }
            Err(err) => Err(err.into()),
        }
    }

    pub async fn back_to_phone(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        inner.login = Login::Idle;
        Ok(if inner.keys.is_none() {
            UiState::NeedKeys
        } else {
            UiState::NeedPhone
        })
    }

    pub async fn log_out(&self) -> Result<UiState, UiError> {
        let mut inner = self.inner.lock().await;
        if let Some(conn) = &inner.connection {
            let _ = tokio::time::timeout(LOGOUT_WAIT, conn.client.sign_out()).await;
        }
        self.forget_account(&mut inner).await?;
        Ok(if inner.keys.is_none() {
            UiState::NeedKeys
        } else {
            UiState::NeedPhone
        })
    }

    async fn current(&self, inner: &mut Inner) -> Result<UiState, UiError> {
        if inner.keys.is_none() {
            return Ok(UiState::NeedKeys);
        }
        match &inner.login {
            Login::CodeSent { sent, .. } => return Ok(UiState::NeedCode { sent: sent.clone() }),
            Login::Qr { url } => {
                let (path, size) = login::qr_path(url)
                    .ok_or_else(|| UiError::internal("failed to draw QR code"))?;
                return Ok(UiState::NeedQr { path, size });
            }
            Login::PasswordNeeded(token) => {
                return Ok(UiState::NeedPassword {
                    hint: token.hint().map(str::to_owned),
                });
            }
            Login::Idle => {}
        }

        let connection = self.connect(inner)?;
        if let Some(me) = &connection.me {
            return Ok(UiState::Ready { me: me.clone() });
        }
        if !connection.client.is_authorized().await? {
            return Ok(UiState::NeedPhone);
        }
        let user = connection.client.get_me().await?;
        let me = Me {
            id: user.id().bare_id().unwrap_or_default(),
            name: user.full_name(),
            username: user.username().map(str::to_owned),
        };
        connection.me = Some(me.clone());
        if let Some(receiver) = connection.updates.take() {
            connection.update_task = Some(tokio::spawn(updates::run(
                connection.client.clone(),
                receiver,
                Arc::clone(&connection.session),
                Arc::clone(&connection.db),
                Arc::clone(&self.ui),
            )));
        }
        Ok(UiState::Ready { me })
    }

    fn connect<'a>(&self, inner: &'a mut Inner) -> Result<&'a mut Connection, UiError> {
        let keys = inner
            .keys
            .as_ref()
            .ok_or_else(|| UiError::new("KEYS_MISSING", "API keys are not set"))?;

        if inner.connection.is_none() {
            let (db, session) = self.open_session()?;
            let session = Arc::new(session);
            let params = ConnectionParams {
                app_version: env!("CARGO_PKG_VERSION").to_owned(),
                retry_policy: Box::new(AutoSleep {
                    tries: NonZeroU32::new(2).unwrap_or(NonZeroU32::MIN),
                    threshold: Duration::from_secs(3),
                    io_errors_as_flood_of: Some(Duration::from_secs(1)),
                }),
                proxy_url: self.proxy.lock().ok().and_then(|p| p.connection_url()),
                transport: if self.proxy.lock().ok().is_some_and(|p| p.active() && p.is_websocket()) {
                    Box::new(|| {
                        Box::new(grammers_mtproto::transport::Obfuscated::new(
                            grammers_mtproto::transport::Intermediate::new(),
                        ))
                    })
                } else {
                    Box::new(|| Box::new(grammers_mtproto::transport::Full::new()))
                },
                ..Default::default()
            };
            let SenderPool {
                runner,
                handle,
                updates,
            } = SenderPool::with_configuration(Arc::clone(&session), keys.api_id, params);

            inner.connection = Some(Connection {
                client: Client::new(handle),
                session,
                db,
                pool_task: tokio::spawn(runner.run()),
                updates: Some(updates),
                update_task: None,
                me: None,
            });
        }
        inner
            .connection
            .as_mut()
            .ok_or_else(|| UiError::internal("connection unavailable"))
    }

    fn open_session(&self) -> Result<(Db, SqliteSession), UiError> {
        std::fs::create_dir_all(&self.data_dir)?;
        self.lock_instance()?;
        let db = store::open(self.data_dir.join(DB_FILE))?;
        let session = SqliteSession::load(Arc::clone(&db)).map_err(UiError::internal)?;
        Ok((db, session))
    }

    fn lock_instance(&self) -> Result<(), UiError> {
        let mut slot = self
            .instance_lock
            .lock()
            .map_err(|_| UiError::internal("instance lock is poisoned"))?;
        if slot.is_some() {
            return Ok(());
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.data_dir.join(LOCK_FILE))?;
        match file.try_lock() {
            Ok(()) => {
                *slot = Some(file);
                Ok(())
            }
            Err(std::fs::TryLockError::WouldBlock) => Err(UiError::new(
                "ALREADY_RUNNING",
                "Oxitrack is already running with this account",
            )),
            Err(std::fs::TryLockError::Error(err)) => Err(err.into()),
        }
    }

    async fn disconnect(&self, inner: &mut Inner) -> Option<Arc<SqliteSession>> {
        inner.login = Login::Idle;
        let connection = inner.connection.take()?;
        if let Some(task) = connection.update_task {
            task.abort();
        }
        connection.pool_task.abort();
        Some(connection.session)
    }

    async fn forget_account(&self, inner: &mut Inner) -> Result<(), UiError> {
        if let Some(session) = self.disconnect(inner).await {
            session.wipe().map_err(UiError::internal)?;
        } else if self.data_dir.join(DB_FILE).exists() {
            let db = store::open(self.data_dir.join(DB_FILE))?;
            let session = SqliteSession::load(db).map_err(UiError::internal)?;
            session.wipe().map_err(UiError::internal)?;
        }
        Ok(())
    }

    /// Loads people from dialogs & contacts, caching group/channel names for typing logs.
    pub async fn load_candidates(&self) -> Result<Vec<CandidateUser>, UiError> {
        let handles = self.handles().await?;
        let mut seen = HashSet::new();
        let mut list = Vec::new();
        let mut dialogs = handles.client.iter_dialogs();
        let mut count = 0usize;

        while let Some(dialog) = dialogs.next().await? {
            count += 1;
            let peer = dialog.peer();
            let pid = updates::dialog_id(peer.id());
            if let Ok(conn) = handles.db.lock() {
                let title = match peer {
                    Peer::User(u) => u.full_name(),
                    other => other.name().unwrap_or_default().to_owned(),
                };
                let uname = peer.username().unwrap_or_default();
                let kind = match peer {
                    Peer::User(_) => "user",
                    Peer::Group(_) => "group",
                    Peer::Channel(_) => "channel",
                    _ => "other",
                };
                let _ = store::remember_peer(&conn, pid, &title, uname, kind);
            }
            if let Peer::User(u) = peer
                && let tl::enums::User::User(raw) = &u.raw
                && !raw.is_self
                && !raw.bot
                && !raw.deleted
                && seen.insert(raw.id)
            {
                list.push(candidate_from_raw(raw, "dialog"));
            }
            if count >= 250 {
                break;
            }
        }

        // Contacts too (people who may not have an active dialog at the top).
        if let Ok(tl::enums::contacts::Contacts::Contacts(c)) = handles
            .client
            .invoke(&tl::functions::contacts::GetContacts { hash: 0 })
            .await
        {
            let peers: Vec<PeerInfo> = c.users.iter().cloned().map(PeerInfo::from).collect();
            let _ = handles.session.cache_peers(peers).await;
            for user in c.users {
                if let tl::enums::User::User(raw) = user
                    && !raw.is_self
                    && !raw.bot
                    && !raw.deleted
                    && seen.insert(raw.id)
                {
                    list.push(candidate_from_raw(&raw, "contact"));
                }
            }
        }

        list.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
        Ok(list)
    }

    /// Searches users by `@username`, numeric `user_id`, or query text (`contacts.search`).
    pub async fn find_user(&self, query: &str) -> Result<Vec<CandidateUser>, UiError> {
        let handles = self.handles().await?;
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return Ok(Vec::new());
        }

        // Numeric user ID
        if let Ok(uid) = trimmed.parse::<i64>() {
            if let Some(pid) = PeerId::user(uid)
                && let Ok(Some(pref)) = handles.session.peer_ref(pid).await
            {
                let req = tl::functions::users::GetUsers {
                    id: vec![(&pref).into()],
                };
                if let Ok(users) = handles.client.invoke(&req).await {
                    for user in users {
                        if let tl::enums::User::User(raw) = user {
                            return Ok(vec![candidate_from_raw(&raw, "id")]);
                        }
                    }
                }
            }
            return Err(UiError::new(
                "USER_ID_NOT_CACHED",
                "User ID is not in your chats/contacts cache yet. Enter @username or load dialogs first.",
            ));
        }

        // Exact @username lookup
        let clean_uname = trimmed.trim_start_matches('@');
        if !clean_uname.contains(' ') && clean_uname.len() >= 3 {
            let req = tl::functions::contacts::ResolveUsername {
                username: clean_uname.to_owned(),
                referer: None,
            };
            if let Ok(tl::enums::contacts::ResolvedPeer::Peer(found)) =
                handles.client.invoke(&req).await
            {
                let peers: Vec<PeerInfo> = found.users.iter().cloned().map(PeerInfo::from).collect();
                let _ = handles.session.cache_peers(peers).await;
                let users: Vec<CandidateUser> = found
                    .users
                    .iter()
                    .filter_map(|u| match u {
                        tl::enums::User::User(raw) if !raw.bot => {
                            Some(candidate_from_raw(raw, "username"))
                        }
                        _ => None,
                    })
                    .collect();
                if !users.is_empty() {
                    return Ok(users);
                }
            }
        }

        // Fallback search via contacts.search
        let req = tl::functions::contacts::Search {
            broadcasts: false,
            bots: false,
            q: trimmed.to_owned(),
            limit: 20,
        };
        let tl::enums::contacts::Found::Found(found) = handles.client.invoke(&req).await?;
        let peers: Vec<PeerInfo> = found.users.iter().cloned().map(PeerInfo::from).collect();
        let _ = handles.session.cache_peers(peers).await;
        let users = found
            .users
            .iter()
            .filter_map(|u| match u {
                tl::enums::User::User(raw) if !raw.is_self && !raw.bot && !raw.deleted => {
                    Some(candidate_from_raw(raw, "search"))
                }
                _ => None,
            })
            .collect();
        Ok(users)
    }

    pub async fn fetch_avatar(&self, user_id: i64, photo_id: &str) -> Result<String, UiError> {
        let photo: i64 = photo_id
            .parse()
            .map_err(|_| UiError::new("MEDIA_EMPTY", "no photo"))?;
        let path = self
            .cache_dir
            .join("avatars")
            .join(format!("{user_id}_{photo}.jpg"));
        if path.is_file() {
            return Ok(path.to_string_lossy().into_owned());
        }
        let handles = self.handles().await?;
        let pid = PeerId::user(user_id).ok_or_else(|| UiError::new("PEER_UNKNOWN", "bad user id"))?;
        let pref = handles
            .session
            .peer_ref(pid)
            .await
            .map_err(UiError::internal)?
            .ok_or_else(|| UiError::new("PEER_UNKNOWN", "unknown peer"))?;
        let _permit = self.downloads.acquire().await.map_err(UiError::internal)?;
        let src = AvatarSource {
            location: tl::types::InputPeerPhotoFileLocation {
                big: false,
                peer: pref.into(),
                photo_id: photo,
            }
            .into(),
        };
        let mut bytes = Vec::new();
        let mut dl = handles.client.iter_download(&src);
        while let Some(chunk) = dl.next().await? {
            bytes.extend_from_slice(&chunk);
        }
        if bytes.is_empty() {
            return Err(UiError::new("MEDIA_EMPTY", "empty avatar"));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, &bytes)?;
        Ok(path.to_string_lossy().into_owned())
    }
}

fn candidate_from_raw(raw: &tl::types::User, source: &str) -> CandidateUser {
    let (status_kind, status_at) =
        updates::presence_parts(raw.status.as_ref().unwrap_or(&tl::enums::UserStatus::Empty));
    let photo_id = match &raw.photo {
        Some(tl::enums::UserProfilePhoto::Photo(p)) => p.photo_id.to_string(),
        _ => String::new(),
    };
    CandidateUser {
        user_id: raw.id,
        name: updates::full_name(raw.first_name.as_deref(), raw.last_name.as_deref(), raw.id),
        username: raw.username.clone().unwrap_or_default(),
        phone: raw.phone.clone().unwrap_or_default(),
        photo_id,
        status_kind: status_kind.to_owned(),
        status_at,
        source_label: source.to_owned(),
    }
}

fn wrong_stage() -> UiError {
    UiError::new("WRONG_STAGE", "this login step is no longer pending")
}
