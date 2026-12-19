use super::*;
use anyhow::{ensure, Context as _, Result};
use std::{
    fs::File,
    io::{Read, Write},
    path::Path,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};

// В ответе export_settings есть открытые пароли. Записываем только зашифрованную
// копию, привязанную к профилю Windows. Старые JSON остаются доступны для импорта.
const HEADER: &[u8] = b"SteadyBackup:dpapi:v1\n";
fn protect(bytes: &[u8], encrypt: bool) -> Result<Vec<u8>> {
    let input = CRYPT_INTEGER_BLOB {
        pbData: bytes.as_ptr().cast_mut(),
        cbData: bytes.len().try_into()?,
    };
    let mut output = CRYPT_INTEGER_BLOB::default();
    // Буфер выделяет DPAPI, освобождаем его сразу после копирования.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null(),
                null(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        ensure!(
            ok != 0 && !output.pbData.is_null(),
            "Не удалось обработать файл с помощью DPAPI"
        );
        let result = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(result)
    }
}
fn export(path: &Path) -> Result<String> {
    let reply = ipc::call(json!({"cmd":"export_settings"}))?;
    let contents = text(&reply["text"]);
    ensure!(!contents.is_empty(), "Пустой ответ экспорта");
    let encrypted = protect(contents.as_bytes(), true)?;
    let mut tmp = path.as_os_str().to_os_string();
    tmp.push(format!(".{}.tmp", std::process::id()));
    let mut file = File::create_new(&tmp)?;
    file.write_all(HEADER)?;
    file.write_all(&encrypted)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(tmp, path)?;
    Ok(format!(
        "Копия сохранена. Заданий: {}. {}",
        reply["jobs"],
        list(&reply["warnings"])
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n")
    ))
}
fn preview(path: &Path, replace: bool) -> Result<(String, Value)> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(9 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= 9 * 1024 * 1024, "Файл слишком большой");
    let data = if let Some(blob) = bytes.strip_prefix(HEADER) {
        protect(blob, false)?
    } else {
        bytes
    };
    let contents = String::from_utf8(data).context("Не удалось прочитать файл настроек")?;
    let v: Value = serde_json::from_str(&contents).context("Неверный формат файла настроек")?;
    ensure!(
        v["format"] == "steadybackup",
        "Это не файл настроек SteadyBackup"
    );
    let mode = if replace {
        "Отсутствующие в файле задания, хранилища и подключения будут удалены!"
    } else {
        "Записи с совпадающими идентификаторами будут обновлены."
    };
    let msg=format!("Импортировать задания ({}), хранилища ({}) и подключения ({})? {mode} Пропущенные задания могут запуститься сразу. Используйте только доверенные файлы.",list(&v["jobs"]).len(),list(&v["storages"]).len(),list(&v["connections"]).len());
    Ok((
        msg,
        json!({"cmd":"import_settings","text":contents,"replace":replace}),
    ))
}
impl Client {
    pub fn transfer(&mut self, save: bool, replace: bool, cx: &mut Context<Self>) {
        if self.locked || !self.admin() {
            return;
        }
        let epoch = self.epoch;
        self.busy = true;
        cx.spawn(async move |weak, cx| {
            let path = if save {
                let home = std::env::var_os("USERPROFILE").unwrap_or_default();
                let dialog = cx.update(|cx| {
                    cx.prompt_for_new_path(Path::new(&home), Some("SteadyBackup.sbk"))
                });
                match dialog {
                    Ok(d) => d.await.ok().and_then(Result::ok).flatten(),
                    Err(_) => None,
                }
            } else {
                let dialog = cx.update(|cx| {
                    cx.prompt_for_paths(PathPromptOptions {
                        files: true,
                        directories: false,
                        multiple: false,
                        prompt: None,
                    })
                });
                match dialog {
                    Ok(d) => d
                        .await
                        .ok()
                        .and_then(Result::ok)
                        .flatten()
                        .and_then(|v| v.into_iter().next()),
                    Err(_) => None,
                }
            };
            if !weak
                .update(cx, |s, _| s.epoch == epoch && !s.locked)
                .unwrap_or(false)
            {
                return;
            }
            let result = cx
                .background_executor()
                .spawn(async move {
                    let Some(path) = path else {
                        return Ok((String::new(), Value::Null));
                    };
                    if save {
                        export(&path).map(|s| (s, Value::Null))
                    } else {
                        preview(&path, replace)
                    }
                })
                .await;
            let _ = weak.update(cx, |s, cx| {
                if s.epoch != epoch {
                    return;
                }
                s.busy = false;
                match result {
                    Ok((msg, v)) if v.is_null() => s.notice = msg,
                    Ok(pair) => s.confirm = Some(pair),
                    Err(e) => s.notice = e.to_string(),
                }
                cx.notify()
            });
        })
        .detach()
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn profile_encryption() {
        let data = b"test data";
        let mut encrypted = super::protect(data, true).unwrap();
        assert_ne!(&encrypted, data);
        assert_eq!(super::protect(&encrypted, false).unwrap(), data);
        encrypted[0] ^= 1;
        assert!(super::protect(&encrypted, false).is_err());
    }
}
