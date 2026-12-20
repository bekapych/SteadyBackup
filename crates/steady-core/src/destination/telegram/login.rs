use anyhow::{anyhow, bail, ensure, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use grammers_client::session::updates::UpdatesLike;
use grammers_client::{
    client::{LoginToken, PasswordToken, SignInError},
    peer::Peer,
    session::{storages::MemorySession, types::PeerRef, Session, SessionData},
    tl, Client, SenderPool,
};
use serde::{Deserialize, Serialize};
use std::{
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
            let mut dialogs = conn.client.iter_dialogs();
            while let Some(d) = dialogs.next().await? {
                if let Peer::Channel(c) = d.peer() {
                    if c.raw.id == account.channel {
                        ensure!(
                            c.raw.creator && c.username().is_none() && c.usernames().is_empty(),
                            "Telegram: требуется собственный приватный канал"
                        );
                        return c
                            .to_ref()
                            .await
                            .map_err(|_| anyhow!("Telegram: ошибка сессии"))?
                            .context("Telegram: нет доступа к каналу");
                    }
                }
            }
            bail!("Telegram: канал недоступен")
        })?;
        Ok((conn, peer))
    }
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

async fn channel(client: &Client, existing: Option<i64>) -> Result<i64> {
    if let Some(id) = existing {
        let mut dialogs = client.iter_dialogs();
        while let Some(d) = dialogs.next().await? {
            if let Peer::Channel(c) = d.peer() {
                if c.raw.id == id
                    && c.raw.creator
                    && c.username().is_none()
                    && c.usernames().is_empty()
                {
                    return Ok(id);
                }
            }
        }
        bail!("Telegram: не найден собственный приватный канал с этим номером")
    }
    let updates = client
        .invoke(&tl::functions::channels::CreateChannel {
            broadcast: true,
            megagroup: false,
            for_import: false,
            forum: false,
            title: "SteadyBackup".into(),
            about: "Зашифрованные резервные копии SteadyBackup".into(),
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
                    && c.title == "SteadyBackup" =>
            {
                Some(c.id)
            }
            _ => None,
        })
        .context("Telegram: канал не создан")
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
