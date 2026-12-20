//! Общий пароль службы. Сеансы живут только в памяти и привязаны к сеансу Windows.
use anyhow::{bail, ensure, Context, Result};
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    fs,
    path::Path,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[derive(Default)]
pub struct Access {
    sessions: HashMap<Uuid, (u32, bool, Instant)>,
    failures: u32,
    retry: Option<Instant>,
}

impl Access {
    pub fn check(
        &mut self,
        dir: &Path,
        q: &Value,
        admin: bool,
        desktop: u32,
    ) -> Result<Option<Value>> {
        let file = dir.join("access.dat");
        let stored = match fs::read_to_string(&file) {
            Ok(s) => Some(s),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context("Не удалось прочитать параметры входа"),
        };
        let enabled = !matches!(stored.as_deref(), None | Some("disabled"));
        let cmd = q["cmd"].as_str().unwrap_or_default();
        let key = q["session"].as_str().and_then(|s| Uuid::parse_str(s).ok());
        self.sessions
            .retain(|_, (_, _, last)| last.elapsed() < Duration::from_secs(900));
        let active = key
            .and_then(|k| self.sessions.get_mut(&k))
            .filter(|(d, a, _)| *d == desktop && *a == admin);
        let valid = active.is_some();
        if let Some((_, _, last)) = active {
            *last = Instant::now();
        }
        match cmd {
            "auth_status" => {
                return Ok(Some(
                    json!({"enabled":enabled,"valid":valid,"configured":stored.is_some()}),
                ))
            }
            "auth_logout" => {
                if let Some(k) = key.filter(|_| valid) {
                    self.sessions.remove(&k);
                }
                return Ok(Some(Value::Null));
            }
            "auth_login" => ensure!(enabled, "Общий пароль не установлен"),
            _ => {
                ensure!(!enabled || valid, "Требуется вход в SteadyBackup");
                if cmd != "auth_change" {
                    return Ok(None);
                }
                ensure!(admin, "Изменять пароль может только администратор");
            }
        }
        if enabled {
            if self.retry.is_some_and(|t| t > Instant::now()) {
                bail!("Слишком много попыток. Повторите вход позже");
            }
            let encrypted = stored.as_deref().context("Нет записи пароля")?;
            ensure!(encrypted.starts_with("dpapi:"), "Повреждена запись пароля");
            let hash = steady_core::secret::reveal(encrypted)?;
            let parsed = PasswordHash::new(&hash)
                .map_err(|_| anyhow::anyhow!("Повреждена запись пароля"))?;
            ensure!(
                parsed.algorithm.as_str() == "argon2id"
                    && parsed.params.to_string() == "m=19456,t=2,p=1",
                "Повреждена запись пароля"
            );
            let pw = q["password"].as_str().unwrap_or_default();
            if pw.len() > 1024
                || Argon2::default()
                    .verify_password(pw.as_bytes(), &parsed)
                    .is_err()
            {
                self.failures = (self.failures + 1).min(6);
                self.retry = Some(Instant::now() + Duration::from_millis(500 << self.failures));
                bail!("Неверный пароль");
            }
            self.failures = 0;
            self.retry = None;
        }
        if cmd == "auth_change" {
            let remove = q["remove"] == true;
            let record = if remove {
                ensure!(enabled, "Общий пароль не установлен");
                "disabled".to_owned()
            } else {
                let new = q["new_password"].as_str().unwrap_or_default();
                ensure!(
                    new.trim().chars().count() >= 8 && new.len() <= 1024,
                    "Введите минимум 8 символов, максимум 1024 байта"
                );
                let salt = SaltString::generate(&mut rand_core::OsRng);
                let hash = Argon2::default()
                    .hash_password(new.as_bytes(), &salt)
                    .map_err(|_| anyhow::anyhow!("Ошибка создания пароля"))?;
                steady_core::secret::protect_str(&hash.to_string())?
            };
            steady_core::util::write_atomic(&file, record.as_bytes())?;
            self.sessions.clear();
            if remove {
                return Ok(Some(json!({"enabled":false})));
            }
        }
        ensure!(
            self.sessions.len() < 1024,
            "Превышено число активных сеансов"
        );
        let id = Uuid::new_v4();
        self.sessions.insert(id, (desktop, admin, Instant::now()));
        Ok(Some(json!({"enabled":true,"session":id})))
    }
}
