use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use grammers_client::session::updates::UpdatesLike;
use grammers_client::{
    client::{LoginToken, PasswordToken, SignInError},
    session::{
        storages::MemorySession,
        types::{PeerAuth, PeerId, PeerRef},
        Session, SessionData,
    },
    tl, Client, SenderPool,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    future::Future,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::Receiver;
use uuid::Uuid;
mod qr;
pub use qr::{qr_poll, qr_start};

#[derive(Serialize, Deserialize)]
struct Account {
    /// Идентификатор приложения Telegram.
    api: i32,
    /// Основной дата-центр авторизованного пользователя.
    dc: i32,
    /// Ключ авторизации MTProto, только внутри защищённой записи DPAPI.
    key: String,
    /// Фиксированный числовой идентификатор приватного канала.
    channel: i64,
}

pub(super) struct Connection {
    pub client: Client,
    session: Arc<MemorySession>,
    runtime: Runtime,
}
impl Connection {
    fn new(api: i32, data: SessionData) -> Result<Self> {
        Ok(Self::with_updates(api, data)?.0)
    }
    fn with_updates(api: i32, data: SessionData) -> Result<(Self, Receiver<UpdatesLike>)> {
        let runtime = crate::util::runtime()?;
        let session = Arc::new(MemorySession::from(data));
        let (client, updates) = {
            let _guard = runtime.enter();
            let SenderPool {
                runner,
                handle,
                updates,
            } = SenderPool::new(session.clone(), api);
            runtime.spawn(runner.run());
            (Client::new(handle), updates)
        };
        Ok((
            Self {
                client,
                session,
                runtime,
            },
            updates,
        ))
    }
    pub fn run<T>(&self, timeout: Duration, future: impl Future<Output = Result<T>>) -> Result<T> {
        self.runtime.block_on(async{
            let operation=tokio::time::timeout(timeout,future);
            tokio::pin!(operation);
            loop {
                crate::process::check_cancel()?;
                tokio::select!{
                    value=&mut operation=>return value.context("Telegram: превышено время ожидания")?,
                    _=tokio::time::sleep(Duration::from_millis(500))=>{}
                }
            }
        })
    }
    pub fn load(dir: &Path, id: Uuid) -> Result<(Self, PeerRef)> {
        let record = fs::read_to_string(dir.join("telegram").join(format!("{id}.dat")))
            .context("Telegram: выполните вход в настройках хранилища")?;
        ensure!(
            record.starts_with("dpapi:"),
            "Telegram: недопустимая запись"
        );
        let account: Account = serde_json::from_str(&crate::secret::reveal(&record)?)
            .map_err(|_| anyhow!("Telegram: повреждена сессия"))?;
        let mut data = SessionData {
            home_dc: account.dc,
            ..Default::default()
        };
        data.dc_options
            .get_mut(&account.dc)
            .context("Telegram: неизвестный дата-центр")?
            .auth_key = Some(
            STANDARD
                .decode(account.key)?
                .try_into()
                .map_err(|_| anyhow!("Telegram: повреждена сессия"))?,
        );
        let conn = Self::new(account.api, data)?;
        let peer = conn.run(Duration::from_secs(60), async {
            ensure!(
                conn.client.is_authorized().await?,
                "Telegram: войдите повторно"
            );
            let (channels, _) = dialog_channels(&conn.client).await;
            let channel = channels
                .into_iter()
                .find(|c| c.id == account.channel)
                .context("Telegram: канал недоступен")?;
            ensure!(
                channel.is_own_private(),
                "Telegram: требуется собственный приватный канал"
            );
            channel.peer_ref().context("Telegram: нет доступа к каналу")
        })?;
        Ok((conn, peer))
    }
}

pub(super) struct ChannelInfo {
    pub(super) id: i64,
    pub(super) title: String,
    pub(super) creator: bool,
    broadcast: bool,
    username: Option<String>,
    has_usernames: bool,
    access_hash: Option<i64>,
    min: bool,
}

impl ChannelInfo {
    fn from_raw(channel: tl::types::Channel) -> Self {
        let has_usernames = channel
            .usernames
            .as_ref()
            .is_some_and(|usernames| !usernames.is_empty());
        Self {
            id: channel.id,
            title: channel.title,
            creator: channel.creator,
            broadcast: channel.broadcast,
            username: channel.username,
            has_usernames,
            access_hash: channel.access_hash,
            min: channel.min,
        }
    }
    /// Собственный приватный канал, который можно использовать как хранилище.
    pub(super) fn is_own_private(&self) -> bool {
        self.creator
            && self.broadcast
            && !self.min
            && self.username.is_none()
            && !self.has_usernames
    }
    pub(super) fn peer_ref(&self) -> Option<PeerRef> {
        if self.min {
            return None;
        }
        Some(PeerRef {
            id: PeerId::channel(self.id)?,
            auth: PeerAuth::from_hash(self.access_hash?),
        })
    }
}

/// Чтение списка чатов одной папки (0 — основная, 1 — архив) с пагинацией.
async fn list_dialog_channels(client: &Client, folder: i32) -> Result<Vec<ChannelInfo>> {
    const LIMIT: i32 = 100;
    let mut out = Vec::new();
    let mut offset_peer = tl::enums::InputPeer::Empty;
    let mut offset_id = 0i32;
    let mut offset_date = 0i32;
    let mut dialogs_seen = 0usize;
    for _ in 0..50 {
        let result = client
            .invoke(&tl::functions::messages::GetDialogs {
                exclude_pinned: false,
                folder_id: Some(folder),
                offset_date,
                offset_id,
                offset_peer,
                limit: LIMIT,
                hash: 0,
            })
            .await
            .with_context(|| format!("Telegram: чтение списка чатов (папка {folder})"))?;
        let (dialogs, messages, chats, users, total, complete) = match result {
            tl::enums::messages::Dialogs::Dialogs(d) => {
                let total = d.dialogs.len();
                (d.dialogs, d.messages, d.chats, d.users, total, true)
            }
            tl::enums::messages::Dialogs::Slice(s) => (
                s.dialogs,
                s.messages,
                s.chats,
                s.users,
                s.count.max(0) as usize,
                false,
            ),
            tl::enums::messages::Dialogs::NotModified(_) => break,
        };
        let page_len = dialogs.len();
        let mut channels: HashMap<i64, tl::types::Channel> = HashMap::new();
        let mut channel_hashes: HashMap<i64, i64> = HashMap::new();
        for chat in chats {
            match chat {
                tl::enums::Chat::Channel(c) => {
                    if let Some(hash) = c.access_hash {
                        channel_hashes.insert(c.id, hash);
                    }
                    channels.insert(c.id, c);
                }
                tl::enums::Chat::ChannelForbidden(c) => {
                    channel_hashes.insert(c.id, c.access_hash);
                }
                _ => {}
            }
        }
        let mut user_hashes: HashMap<i64, i64> = HashMap::new();
        for user in users {
            if let tl::enums::User::User(u) = user {
                if let Some(hash) = u.access_hash {
                    user_hashes.insert(u.id, hash);
                }
            }
        }
        let ids: Vec<i64> = dialogs
            .iter()
            .filter_map(|d| match d {
                tl::enums::Dialog::Dialog(d) => match &d.peer {
                    tl::enums::Peer::Channel(p) => Some(p.channel_id),
                    _ => None,
                },
                _ => None,
            })
            .collect();
        for id in ids {
            if let Some(channel) = channels.remove(&id) {
                out.push(ChannelInfo::from_raw(channel));
            }
        }
        dialogs_seen += page_len;
        if complete || page_len == 0 || page_len < LIMIT as usize || dialogs_seen >= total {
            break;
        }
        let Some(tl::enums::Dialog::Dialog(last)) = dialogs.last() else {
            break;
        };
        offset_id = last.top_message;
        offset_date = messages
            .iter()
            .find_map(|msg| match msg {
                tl::enums::Message::Message(m) if m.id == last.top_message => Some(m.date),
                tl::enums::Message::Service(m) if m.id == last.top_message => Some(m.date),
                _ => None,
            })
            .unwrap_or(0);
        offset_peer = match &last.peer {
            tl::enums::Peer::Channel(p) => tl::enums::InputPeer::Channel(tl::types::InputPeerChannel {
                channel_id: p.channel_id,
                access_hash: channel_hashes.get(&p.channel_id).copied().unwrap_or(0),
            }),
            tl::enums::Peer::Chat(p) => tl::enums::InputPeer::Chat(tl::types::InputPeerChat {
                chat_id: p.chat_id,
            }),
            tl::enums::Peer::User(p) => tl::enums::InputPeer::User(tl::types::InputPeerUser {
                user_id: p.user_id,
                access_hash: user_hashes.get(&p.user_id).copied().unwrap_or(0),
            }),
        };
    }
    Ok(out)
}

/// Сканирует основную папку и архив. Флаг `complete` ложен, если хотя бы одна
/// папка не прочиталась: тогда нельзя считать отсутствие канала доказанным.
pub(super) async fn dialog_channels(client: &Client) -> (Vec<ChannelInfo>, bool) {
    let mut out: Vec<ChannelInfo> = Vec::new();
    let mut seen = HashSet::new();
    let mut complete = true;
    for folder in [0, 1] {
        match list_dialog_channels(client, folder).await {
            Ok(list) => {
                for channel in list {
                    if seen.insert(channel.id) {
                        out.push(channel);
                    }
                }
            }
            Err(err) => {
                complete = false;
                tracing::warn!(
                    "Telegram: не удалось прочитать список чатов (папка {folder}): {err:#}"
                );
            }
        }
    }
    (out, complete)
}

enum Step {
    Qr(qr::Waiting),
    Code(LoginToken),
    Password(PasswordToken),
}
struct Pending {
    desktop: u32,
    id: Uuid,
    started: Instant,
    api: i32,
    channel: Option<i64>,
    connection: Connection,
    step: Step,
}
// Единственный активный мастер входа. Одноразовые коды и пароль не сохраняются.
static FLOW: Mutex<Option<Pending>> = Mutex::new(None);

pub fn cancel_login(id: Uuid, desktop: u32) -> Result<()> {
    let mut slot = FLOW
        .lock()
        .map_err(|_| anyhow!("Telegram: вход недоступен"))?;
    if slot
        .as_ref()
        .is_some_and(|p| p.id == id && p.desktop == desktop)
    {
        *slot = None;
    }
    Ok(())
}

fn parameters(api: i32, hash: &str, existing: &str) -> Result<Option<i64>> {
    ensure!(
        api > 0 && hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
        "Telegram: укажите API ID и API Hash с my.telegram.org"
    );
    let channel = if existing.trim().is_empty() {
        None
    } else {
        Some(
            existing
                .trim()
                .strip_prefix("-100")
                .unwrap_or(existing.trim())
                .parse::<i64>()
                .ok()
                .filter(|v| *v > 0)
                .context("Telegram: неверный номер канала")?,
        )
    };
    Ok(channel)
}

pub fn start(api: i32, hash: &str, phone: &str, existing: &str, desktop: u32) -> Result<Uuid> {
    let channel = parameters(api, hash, existing)?;
    ensure!(
        phone.starts_with('+')
            && (7..=16).contains(&phone.len())
            && phone[1..].bytes().all(|b| b.is_ascii_digit()),
        "Telegram: укажите номер с + и кодом страны"
    );
    let connection = Connection::new(api, SessionData::default())?;
    let token=connection.run(Duration::from_secs(60),async{
        connection.client.request_login_code(phone,hash).await.map_err(|_|anyhow!("Telegram: не удалось запросить код. Проверьте номер, API и ограничения Telegram"))
    })?;
    let id = Uuid::new_v4();
    *FLOW
        .lock()
        .map_err(|_| anyhow!("Telegram: вход недоступен"))? = Some(Pending {
        desktop,
        id,
        api,
        started: Instant::now(),
        connection,
        channel,
        step: Step::Code(token),
    });
    Ok(id)
}

/// Оценка канала-кандидата по образцу `scoreStorageChannelCandidate` из TeleDrive.
async fn score_channel(client: &Client, reference: PeerRef, creator: bool) -> usize {
    let mut score = usize::from(creator);
    let mut saw_index = false;
    let recent = async {
        let mut iter = client.iter_messages(reference).limit(20);
        let mut out = Vec::new();
        while let Some(msg) = iter
            .next()
            .await
            .context("Telegram: чтение сообщений канала")?
        {
            out.push(msg);
        }
        Ok::<_, anyhow::Error>(out)
    }
    .await;
    let recent = match recent {
        Ok(list) => list,
        Err(err) => {
            tracing::warn!("Telegram: не удалось проверить канал-кандидат: {err:#}");
            return score;
        }
    };
    if !recent.is_empty() {
        score += 5;
    }
    for msg in &recent {
        let text = msg.text();
        if text.contains("teledrive_index") {
            score += 100;
            saw_index = true;
            break;
        }
        if text.starts_with("teledrive_file:") {
            score += 20;
        }
    }
    if !saw_index {
        let searched = async {
            let mut iter = client
                .search_messages(reference)
                .query("teledrive_index")
                .limit(5);
            let mut out = Vec::new();
            while let Some(msg) = iter
                .next()
                .await
                .context("Telegram: поиск индекса TeleDrive")?
            {
                out.push(msg);
            }
            Ok::<_, anyhow::Error>(out)
        }
        .await;
        match searched {
            Ok(found) => {
                if found
                    .iter()
                    .any(|msg| msg.text().contains("teledrive_index"))
                {
                    score += 100;
                    saw_index = true;
                }
            }
            Err(err) => {
                tracing::warn!("Telegram: не удалось проверить канал-кандидат: {err:#}");
                return score;
            }
        }
    }
    if !saw_index {
        let pinned = async {
            let mut iter = client
                .search_messages(reference)
                .filter(tl::enums::MessagesFilter::InputMessagesFilterPinned)
                .limit(10);
            let mut out = Vec::new();
            while let Some(msg) = iter
                .next()
                .await
                .context("Telegram: чтение закреплённых сообщений канала")?
            {
                out.push(msg);
            }
            Ok::<_, anyhow::Error>(out)
        }
        .await;
        match pinned {
            Ok(found) => {
                if found
                    .iter()
                    .any(|msg| msg.text().contains("teledrive_index"))
                {
                    score += 100;
                }
            }
            Err(err) => tracing::warn!("Telegram: не удалось проверить канал-кандидат: {err:#}"),
        }
    }
    score
}

async fn channel(client: &Client, existing: Option<i64>) -> Result<i64> {
    let (channels, complete) = dialog_channels(client).await;
    if let Some(id) = existing {
        let Some(candidate) = channels.into_iter().find(|c| c.id == id) else {
            if !complete {
                bail!("Telegram: не удалось проверить список чатов. Проверьте подключение и повторите");
            }
            bail!("Telegram: не найден собственный приватный канал с этим номером");
        };
        ensure!(
            candidate.is_own_private(),
            "Telegram: требуется собственный приватный канал"
        );
        return Ok(id);
    }
    let matches: Vec<ChannelInfo> = channels
        .into_iter()
        .filter(|c| c.is_own_private() && is_storage_title(&c.title))
        .collect();
    if matches.len() == 1 {
        return Ok(matches[0].id);
    }
    if matches.len() > 1 {
        // Если подходящих каналов несколько, выбираем тот, где уже есть индекс TeleDrive.
        let mut best: Option<(usize, i64)> = None;
        for candidate in &matches {
            let score = match candidate.peer_ref() {
                Some(reference) => score_channel(client, reference, candidate.creator).await,
                None => usize::from(candidate.creator),
            };
            if best.is_none_or(|(best_score, _)| score > best_score) {
                best = Some((score, candidate.id));
            }
        }
        if let Some((_, id)) = best {
            return Ok(id);
        }
    }
    // Не создаём второй канал, если список чатов прочитан не полностью.
    if !complete {
        bail!("Telegram: не удалось прочитать список чатов Telegram. Проверьте подключение и повторите");
    }
    let updates = client
        .invoke(&tl::functions::channels::CreateChannel {
            broadcast: true,
            megagroup: false,
            for_import: false,
            forum: false,
            title: STORAGE_TITLE.into(),
            about: "Зашифрованные резервные копии SteadyBackup (совместимо с TeleDrive)".into(),
            geo_point: None,
            address: None,
            ttl_period: None,
        })
        .await
        .context("Telegram: создание приватного канала")?;
    let chats = match updates {
        tl::enums::Updates::Updates(u) => u.chats,
        tl::enums::Updates::Combined(u) => u.chats,
        _ => bail!("Telegram: не удалось определить созданный канал"),
    };
    chats
        .into_iter()
        .find_map(|chat| match chat {
            tl::enums::Chat::Channel(c)
                if c.creator
                    && c.broadcast
                    && c.username.is_none()
                    && c.title == STORAGE_TITLE =>
            {
                Some(c.id)
            }
            _ => None,
        })
        .context("Telegram: канал не создан")
}

pub(super) const STORAGE_TITLE: &str = "TeleDrive Storage";

/// Названия, по которым TeleDrive находит свой канал (channelManager.ts).
pub(super) fn is_storage_title(title: &str) -> bool {
    matches!(
        title.trim().to_ascii_lowercase().as_str(),
        "teledrive storage" | "teledrive-storage" | "teledrive_storage" | "teledrive"
    )
}

pub fn finish(dir: &Path, id: Uuid, value: &str, desktop: u32) -> Result<serde_json::Value> {
    let mut slot = FLOW
        .lock()
        .map_err(|_| anyhow!("Telegram: вход недоступен"))?;
    ensure!(
        slot.as_ref()
            .is_some_and(|p| p.id == id && p.desktop == desktop && !matches!(p.step, Step::Qr(_))),
        "Telegram: запросите новый код"
    );
    let mut p = slot.take().context("Telegram: запросите код")?;
    ensure!(
        p.started.elapsed() < Duration::from_secs(300),
        "Telegram: время входа истекло"
    );
    let conn = &p.connection;
    let result = conn.run(Duration::from_secs(60), async {
        Ok(match p.step {
            Step::Qr(_) => bail!("Telegram: ожидается сканирование QR-кода"),
            Step::Code(ref token) => conn.client.sign_in(token, value.trim()).await,
            Step::Password(token) => conn.client.check_password(token, value.as_bytes()).await,
        })
    })?;
    match result {
        Err(SignInError::PasswordRequired(token)) | Err(SignInError::InvalidPassword(token)) => {
            p.step = Step::Password(token);
            *slot = Some(p);
            return Ok(serde_json::json!({"two_factor":true}));
        }
        Err(_) => bail!("Telegram: вход отклонён. Запросите новый код"),
        Ok(_) => {}
    }
    save(dir, conn, p.channel, p.api)
}

fn save(
    dir: &Path,
    conn: &Connection,
    existing: Option<i64>,
    api: i32,
) -> Result<serde_json::Value> {
    let channel = conn.run(Duration::from_secs(60), channel(&conn.client, existing))?;
    let dc = conn.session.home_dc_id()?;
    let key = conn
        .session
        .dc_option(dc)?
        .and_then(|d| d.auth_key)
        .context("Telegram: сессия недоступна")?;
    let account = Account {
        api,
        channel,
        dc,
        key: STANDARD.encode(key),
    };
    let encrypted = crate::secret::protect_str(&serde_json::to_string(&account)?)?;
    let root = dir.join("telegram");
    let account = Uuid::new_v4();
    crate::util::write_atomic(&root.join(format!("{account}.dat")), encrypted.as_bytes())?;
    Ok(serde_json::json!({"account":account,"channel":channel.to_string()}))
}
