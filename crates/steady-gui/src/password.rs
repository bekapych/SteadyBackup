use anyhow::{bail, ensure, Result};
use argon2::{password_hash::SaltString, Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use rand_core::OsRng;
use windows_sys::Win32::Security::Credentials::*;

const TARGET: &str = "SteadyBackup/GUI/v1";

fn verify(record: &str, password: &str) -> Result<()> {
    let parsed =
        PasswordHash::new(record).map_err(|_| anyhow::anyhow!("Повреждена запись пароля"))?;
    // У записи из хранилища пользователя не должно быть произвольного бюджета памяти.
    ensure!(
        parsed.algorithm.as_str() == "argon2id"
            && parsed.params.to_string() == "m=19456,t=2,p=1"
            && parsed.hash.is_some_and(|h| h.len() == 32)
            && parsed.salt.is_some(),
        "Неверный формат записи пароля"
    );
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .map_err(|_| anyhow::anyhow!("Неверный пароль"))
}

fn change(
    record: Option<&str>,
    current: &str,
    new: Option<(&str, &str)>,
) -> Result<Option<String>> {
    if let Some(record) = record {
        verify(record, current)?;
    }
    let Some((password, confirm)) = new else {
        return Ok(None);
    };
    ensure!(password == confirm, "Пароли не совпадают");
    ensure!(
        password.trim().chars().count() >= 8,
        "Введите минимум 8 символов"
    );
    let salt = SaltString::generate(&mut OsRng);
    let hash = Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map_err(|_| anyhow::anyhow!("Не удалось создать хеш пароля"))?
        .to_string();
    Ok(Some(hash))
}

fn load(target: &str) -> Result<Option<String>> {
    let name: Vec<_> = target.encode_utf16().chain([0]).collect();
    let mut ptr = std::ptr::null_mut();
    // CredReadW выделяет единый буфер; копируем запись до CredFree.
    unsafe {
        if CredReadW(name.as_ptr(), CRED_TYPE_GENERIC, 0, &mut ptr) == 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(windows_sys::Win32::Foundation::ERROR_NOT_FOUND as i32) {
                return Ok(None);
            }
            bail!("Диспетчер учётных данных Windows недоступен: {e}");
        }
        let c = &*ptr;
        let bytes = if c.CredentialBlob.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize).to_vec()
        };
        CredFree(ptr.cast());
        Ok(Some(String::from_utf8(bytes).map_err(|_| {
            anyhow::anyhow!("Повреждена запись пароля")
        })?))
    }
}

fn store(target: &str, record: Option<String>) -> Result<()> {
    let mut name: Vec<_> = target.encode_utf16().chain([0]).collect();
    // Указатели принадлежат локальным буферам, WinAPI копирует данные синхронно.
    let ok = unsafe {
        if let Some(mut record) = record {
            let c = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: name.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                CredentialBlobSize: record.len() as u32,
                CredentialBlob: record.as_mut_ptr(),
                ..Default::default()
            };
            CredWriteW(&c, 0)
        } else {
            CredDeleteW(name.as_ptr(), CRED_TYPE_GENERIC, 0)
        }
    };
    ensure!(
        ok != 0,
        "Не удалось изменить запись пароля: {}",
        std::io::Error::last_os_error()
    );
    Ok(())
}

pub fn enabled() -> Result<bool> {
    Ok(load(TARGET)?.is_some())
}

#[derive(Clone, Copy)]
pub enum Action {
    Unlock,
    Save,
    Remove,
}

pub fn apply(action: Action, fields: [String; 3]) -> Result<bool> {
    let [current, password, confirm] = fields;
    let old = load(TARGET)?;
    if matches!(action, Action::Unlock) {
        verify(
            old.as_deref()
                .ok_or_else(|| anyhow::anyhow!("Запись изменена. Перезапустите программу."))?,
            &current,
        )?;
        return Ok(true);
    }
    let next = change(
        old.as_deref(),
        &current,
        matches!(action, Action::Save).then_some((&password, &confirm)),
    )?;
    let enabled = next.is_some();
    store(TARGET, next)?;
    Ok(enabled)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn windows_credential_roundtrip() {
        let key = format!("SteadyBackup/Test/{}", SaltString::generate(&mut OsRng));
        assert!(load(&key).unwrap().is_none());
        let hash = change(None, "", Some(("test only", "test only"))).unwrap();
        store(&key, hash.clone()).unwrap();
        let read = load(&key);
        store(&key, None).unwrap();
        assert!(read.unwrap() == hash);
        assert!(load(&key).unwrap().is_none());
    }
    #[test]
    fn gate_lifecycle() {
        let hash = change(None, "", Some(("новый пароль", "новый пароль")))
            .unwrap()
            .unwrap();
        assert!(!hash.contains("новый пароль"));
        assert!(verify(&hash, "новый пароль").is_ok());
        assert!(verify(&hash, "неверно").is_err());
        assert!(change(Some(&hash), "", None).is_err());
        let next = change(Some(&hash), "новый пароль", Some(("ещё один", "ещё один")))
            .unwrap()
            .unwrap();
        assert!(verify(&next, "новый пароль").is_err());
        assert!(change(Some(&next), "ещё один", None).unwrap().is_none());
    }

    #[test]
    fn reject_invalid_password_or_record() {
        assert!(change(None, "", Some(("", ""))).is_err());
        assert!(change(None, "", Some(("12345678", "12345679"))).is_err());
        assert!(verify("broken", "").is_err());
    }
}
