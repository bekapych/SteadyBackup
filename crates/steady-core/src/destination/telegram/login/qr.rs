//! Одноразовый QR-код формируется локально. Клиенту нужна только матрица.
use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use grammers_client::tl::enums::{auth::LoginToken as Response, Update, Updates};
use qrcodegen::{QrCode, QrCodeEcc};
use serde_json::{json, Value};

pub(super) struct Waiting {
    hash: String,
    expires: i64,
    updates: Receiver<UpdatesLike>,
}

fn matrix(token: &[u8]) -> Result<Vec<String>> {
    ensure!(
        !token.is_empty() && token.len() <= 256,
        "Telegram: неверный QR-код"
    );
    let url = format!("tg://login?token={}", URL_SAFE_NO_PAD.encode(token));
    let qr = QrCode::encode_text(&url, QrCodeEcc::Medium)
        .map_err(|_| anyhow!("Telegram: не удалось создать QR-код"))?;
    Ok((0..qr.size())
        .map(|y| {
            (0..qr.size())
                .map(|x| if qr.get_module(x, y) { '1' } else { '0' })
                .collect()
        })
        .collect())
}

fn accepted(event: UpdatesLike) -> bool {
    let login = |u: &Update| matches!(u, Update::LoginToken);
    match event {
        UpdatesLike::Updates(Updates::UpdateShort(u)) => login(&u.update),
        UpdatesLike::Updates(Updates::Combined(u)) => u.updates.iter().any(login),
        UpdatesLike::Updates(Updates::Updates(u)) => u.updates.iter().any(login),
        _ => false,
    }
}

async fn export(
    conn: &Connection,
    api: i32,
    hash: &str,
) -> Result<Result<Response, grammers_client::InvocationError>> {
    let result = conn
        .client
        .invoke(&tl::functions::auth::ExportLoginToken {
            api_id: api,
            api_hash: hash.into(),
            except_ids: vec![],
        })
        .await;
    if let Ok(Response::MigrateTo(m)) = result {
        conn.session.set_home_dc_id(m.dc_id).await?;
        return Ok(conn
            .client
            .invoke(&tl::functions::auth::ImportLoginToken { token: m.token })
            .await);
    }
    Ok(result)
}

fn show(id: Uuid, waiting: &mut Waiting, token: tl::types::auth::LoginToken) -> Result<Value> {
    waiting.expires = i64::from(token.expires);
    ensure!(
        waiting.expires > chrono::Utc::now().timestamp(),
        "Telegram: истёк QR-код. Проверьте часы компьютера"
    );
    Ok(json!({"flow":id,"qr":matrix(&token.token)?}))
}

pub fn qr_start(api: i32, hash: &str, existing: &str, desktop: u32) -> Result<Value> {
    let channel = parameters(api, hash, existing)?;
    let (connection, updates) = Connection::with_updates(api, SessionData::default())?;
    let Ok(Response::Token(token)) =
        connection.run(Duration::from_secs(60), export(&connection, api, hash))?
    else {
        bail!("Telegram: не удалось получить QR-код. Проверьте API ID и API Hash")
    };
    let id = Uuid::new_v4();
    let mut waiting = Waiting {
        hash: hash.into(),
        expires: 0,
        updates,
    };
    let reply = show(id, &mut waiting, token)?;
    *FLOW
        .lock()
        .map_err(|_| anyhow!("Telegram: вход недоступен"))? = Some(Pending {
        desktop,
        id,
        started: Instant::now(),
        api,
        channel,
        connection,
        step: Step::Qr(waiting),
    });
    Ok(reply)
}

pub fn qr_poll(dir: &Path, id: Uuid, desktop: u32) -> Result<Value> {
    let mut slot = FLOW
        .lock()
        .map_err(|_| anyhow!("Telegram: вход недоступен"))?;
    ensure!(
        slot.as_ref()
            .is_some_and(|p| p.id == id && p.desktop == desktop && matches!(p.step, Step::Qr(_))),
        "Telegram: запросите новый QR-код"
    );
    let mut p = slot.take().context("Telegram: вход недоступен")?;
    ensure!(
        p.started.elapsed() < Duration::from_secs(300),
        "Telegram: время входа истекло"
    );
    let Step::Qr(waiting) = &mut p.step else {
        bail!("Telegram: требуется QR-код")
    };
    let conn = &p.connection;
    // Однопоточный runtime обрабатывает сообщения Telegram только внутри run().
    let changed = conn.run(Duration::from_secs(2), async {
        tokio::time::timeout(Duration::from_millis(350), async {
            while let Some(event) = waiting.updates.recv().await {
                if accepted(event) {
                    return Ok(true);
                }
            }
            bail!("Telegram: соединение закрыто")
        })
        .await
        .unwrap_or(Ok(false))
    })?;
    let reply = if !changed && chrono::Utc::now().timestamp() < waiting.expires {
        json!({"waiting":true})
    } else {
        match conn.run(Duration::from_secs(60), export(conn, p.api, &waiting.hash))? {
            Ok(Response::Token(token)) => show(id, waiting, token)?,
            Ok(Response::Success(s))
                if matches!(
                    s.authorization,
                    tl::enums::auth::Authorization::Authorization(_)
                ) =>
            {
                return save(dir, conn, p.channel, p.api)
            }
            Err(e) if e.is("SESSION_PASSWORD_NEEDED") => {
                let info = conn.run(Duration::from_secs(30), async {
                    conn.client
                        .invoke(&tl::functions::account::GetPassword {})
                        .await
                        .map_err(|_| anyhow!("Telegram: не удалось запросить параметры 2FA"))
                })?;
                p.step = Step::Password(PasswordToken::new(info.into()));
                json!({"two_factor":true})
            }
            _ => bail!("Telegram: не удалось подтвердить вход. Запросите новый QR-код"),
        }
    };
    *slot = Some(p);
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn qr_encodes_local_telegram_link() -> Result<()> {
        let rows = matrix(&[251, 255])?;
        let expected = QrCode::encode_text("tg://login?token=-_8", QrCodeEcc::Medium).unwrap();
        assert_eq!(rows.len(), expected.size() as usize);
        for (y, row) in rows.iter().enumerate() {
            assert_eq!(row.len(), rows.len());
            for (x, b) in row.bytes().enumerate() {
                assert_eq!(b == b'1', expected.get_module(x as i32, y as i32));
            }
        }
        assert!(matrix(&[]).is_err());
        Ok(())
    }
    #[test]
    fn qr_accepts_only_login_update() {
        let event = |update| {
            UpdatesLike::Updates(Updates::UpdateShort(tl::types::UpdateShort {
                update,
                date: 0,
            }))
        };
        assert!(accepted(event(Update::LoginToken)));
        assert!(!accepted(event(Update::Config)));
    }
}
