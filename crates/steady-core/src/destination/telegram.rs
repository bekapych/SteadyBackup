//! Приватный канал MTProto. Каталог восстанавливается из подписей документов.
mod login;
use super::Target;
use anyhow::{ensure, Context, Result};
use grammers_client::{
    media::{Media, Uploaded},
    message::{InputMessage, Message},
    session::types::PeerRef,
    tl, Client,
};
use login::Connection;
pub use login::{cancel_login, finish, qr_poll, qr_start, start};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use uuid::Uuid;

const LIMIT: u64 = 1900 * 1024 * 1024;
const PREFIX: &str = "SteadyBackup/1 ";

pub(crate) fn limit_volume(v: &mut Option<String>) {
    let size = v.as_deref().and_then(|s| {
        let s = s.trim().to_ascii_lowercase();
        let (number, scale) = match s.as_bytes().last()? {
            b'g' => (&s[..s.len() - 1], 1 << 30),
            b'm' => (&s[..s.len() - 1], 1 << 20),
            b'k' => (&s[..s.len() - 1], 1 << 10),
            b'b' => (&s[..s.len() - 1], 1),
            _ => (s.as_str(), 1),
        };
        number.parse::<u64>().ok()?.checked_mul(scale)
    });
    if !matches!(size, Some(1..=LIMIT)) {
        *v = Some("1900m".into())
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Batch {
    /// Общая метка всех документов одного запуска в этом назначении.
    id: Uuid,
    /// Число томов всех архивов в наборе.
    count: usize,
}
// Конвейер переоткрывает назначение после сетевой ошибки. Сохраняем
// подтверждённое смещение тома в памяти до окончания отправки набора.
#[derive(Clone)]
pub(crate) struct Upload {
    batch: Batch,
    progress: Rc<Cell<Progress>>,
}
#[derive(Clone, Copy, Default)]
struct Progress {
    file_id: i64,
    next: i32,
}
impl Upload {
    pub(crate) fn new(count: usize) -> Result<Self> {
        ensure!(count > 0, "Telegram: пустой набор");
        Ok(Self {
            batch: Batch {
                id: Uuid::new_v4(),
                count,
            },
            progress: Default::default(),
        })
    }
    async fn file(&self, client: &Client, path: &Path, entry: &Entry) -> Result<Uploaded> {
        if entry.size <= 10 * 1024 * 1024 {
            return Ok(client.upload_file(path).await?);
        }
        self.big_file(path, entry, |part| async move {
            Ok(client.invoke(&part).await?)
        })
        .await
    }

    async fn big_file<F>(
        &self,
        path: &Path,
        entry: &Entry,
        mut send: impl FnMut(tl::functions::upload::SaveBigFilePart) -> F,
    ) -> Result<Uploaded>
    where
        F: std::future::Future<Output = Result<bool>>,
    {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        const PART: u64 = 512 * 1024;
        let parts = entry.size.div_ceil(PART) as i32;
        let mut file = tokio::fs::File::open(path).await?;
        let digest = Sha256::digest(serde_json::to_vec(entry)?);
        let file_id = i64::from_le_bytes(digest[..8].try_into()?);
        let saved = self.progress.get();
        let first = if saved.file_id == file_id {
            saved.next
        } else {
            0
        };
        file.seek(std::io::SeekFrom::Start(first as u64 * PART))
            .await?;
        for i in first..parts {
            crate::process::check_cancel()?;
            let mut bytes = vec![0; PART.min(entry.size - i as u64 * PART) as usize];
            file.read_exact(&mut bytes).await?;
            let accepted = send(tl::functions::upload::SaveBigFilePart {
                file_id,
                file_part: i,
                file_total_parts: parts,
                bytes,
            })
            .await?;
            ensure!(accepted, "Telegram: блок не принят");
            self.progress.set(Progress {
                file_id,
                next: i + 1,
            });
        }
        // Если публикация не удалась, сервер мог уже освободить блоки.
        self.progress.set(Progress::default());
        Ok(Uploaded::from_raw(
            tl::types::InputFileBig {
                id: file_id,
                parts,
                name: entry.name.clone(),
            }
            .into(),
        ))
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Entry {
    /// Набор, которому принадлежит документ.
    batch: Batch,
    /// Подпапка внутри канала.
    folder: String,
    /// Исходное имя тома.
    name: String,
    /// Число байтов документа.
    size: u64,
    /// Контрольная сумма содержимого.
    sha256: String,
}

fn valid_name(s: &str) -> bool {
    let Some((base, ext)) = s.rsplit_once(".7z") else {
        return false;
    };
    !base.is_empty()
        && s.encode_utf16().count() <= 255
        && !s
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && (ext.is_empty()
            || ext
                .strip_prefix('.')
                .is_some_and(|n| n.len() >= 3 && n.bytes().all(|c| c.is_ascii_digit())))
        && !matches!(
            s.split('.')
                .next()
                .unwrap_or("")
                .trim_end()
                .to_ascii_uppercase()
                .as_str(),
            "CON" | "PRN" | "NUL" | "AUX" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|p| {
            base.to_ascii_uppercase().starts_with(p)
                && base
                    .split('.')
                    .next()
                    .is_some_and(|v| v.chars().count() == 4)
        })
}

fn parse(msg: &Message) -> Option<Entry> {
    let entry: Entry = serde_json::from_str(msg.text().strip_prefix(PREFIX)?).ok()?;
    if msg.forward_header().is_some()
        || !valid_name(&entry.name)
        || entry.size == 0
        || entry.size > LIMIT
        || entry.sha256.len() != 64
        || !entry.sha256.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return None;
    }
    let Media::Document(doc) = msg.media()? else {
        return None;
    };
    (doc.size()? as u64 == entry.size && doc.name()? == entry.name).then_some(entry)
}

type Catalog = BTreeMap<Uuid, Vec<(i32, Entry)>>;
fn complete(entries: &[(i32, Entry)]) -> bool {
    let Some((_, first)) = entries.first() else {
        return false;
    };
    let mut names = HashSet::new();
    entries.len() == first.batch.count
        && entries.iter().all(|(_, e)| {
            e.batch == first.batch
                && e.folder == first.folder
                && names.insert(e.name.to_lowercase())
        })
}

async fn history(client: &Client, peer: PeerRef, folder: &str, recursive: bool) -> Result<Catalog> {
    let mut messages = client.iter_messages(peer);
    let mut all = Catalog::new();
    while let Some(msg) = messages.next().await.context("Telegram: чтение канала")? {
        crate::process::check_cancel()?;
        if let Some(e) = parse(&msg) {
            if e.folder == folder
                || (recursive
                    && (folder.is_empty()
                        || e.folder
                            .strip_prefix(folder)
                            .is_some_and(|s| s.starts_with('/'))))
            {
                all.entry(e.batch.id).or_default().push((msg.id(), e));
            }
        }
    }
    Ok(all)
}

pub(crate) struct Drive {
    connection: Connection,
    peer: PeerRef,
    folder: String,
    upload: Option<Upload>,
    catalog: Catalog,
}
impl Drive {
    pub(crate) fn open(
        dir: &Path,
        account: Uuid,
        folder: &str,
        upload: Option<Upload>,
    ) -> Result<Self> {
        Self::connect(dir, account, folder, upload, false)
    }
    fn connect(
        dir: &Path,
        account: Uuid,
        folder: &str,
        upload: Option<Upload>,
        recursive: bool,
    ) -> Result<Self> {
        let (connection, peer) = Connection::load(dir, account)?;
        let folder = folder.replace('\\', "/").trim_matches('/').to_owned();
        ensure!(
            folder.len() <= 240 && !folder.chars().any(char::is_control),
            "Telegram: недопустимое имя папки"
        );
        let mut drive = Self {
            connection,
            peer,
            folder,
            upload,
            catalog: Catalog::new(),
        };
        drive.scan(recursive)?;
        Ok(drive)
    }
    fn scan(&mut self, recursive: bool) -> Result<()> {
        self.catalog = self.connection.run(
            Duration::from_secs(90),
            history(&self.connection.client, self.peer, &self.folder, recursive),
        )?;
        Ok(())
    }
    fn verify_batch(&mut self) -> Result<()> {
        if let Some(batch) = self.upload.as_ref().map(|u| u.batch) {
            self.scan(false)?;
            ensure!(
                self.catalog
                    .get(&batch.id)
                    .is_some_and(|v| complete(v) && v.len() == batch.count),
                "Telegram: не подтверждены все тома набора"
            );
        }
        Ok(())
    }
}

fn checksum(path: &Path) -> Result<String> {
    let mut f = fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1024 * 1024];
    loop {
        crate::process::check_cancel()?;
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

impl Target for Drive {
    fn verify(&mut self) -> Result<()> {
        self.verify_batch()
    }
    fn describe(&self) -> String {
        "Telegram".into()
    }
    fn put(&mut self, local: &Path, name: &str) -> Result<()> {
        let upload = self
            .upload
            .as_ref()
            .context("Telegram: разрешена только отправка зашифрованных архивов")?;
        let batch = upload.batch;
        let size = local.metadata()?.len();
        ensure!(
            valid_name(name) && (1..=LIMIT).contains(&size),
            "Telegram: неверное имя или размер тома"
        );
        let entry = Entry {
            batch,
            folder: self.folder.clone(),
            name: name.into(),
            size,
            sha256: checksum(local)?,
        };
        // Если ответ на отправку потерян, при повторном открытии канала
        // узнаём уже принятый документ по набору, имени, размеру и SHA-256.
        if let Some((_, prev)) = self
            .catalog
            .get(&batch.id)
            .and_then(|v| v.iter().find(|(_, e)| e.name == name))
        {
            ensure!(prev == &entry, "Telegram: конфликт томов");
            return Ok(());
        }
        let caption = format!("{PREFIX}{}", serde_json::to_string(&entry)?);
        ensure!(
            caption.encode_utf16().count() <= 1024,
            "Telegram: слишком длинная подпись"
        );
        let client = &self.connection.client;
        let id = self.connection.run(Duration::from_secs(6 * 3600), async {
            let file = upload
                .file(client, local, &entry)
                .await
                .context("Telegram: загрузка тома")?;
            let msg = client
                .send_message(self.peer, InputMessage::new().text(caption).file(file))
                .await
                .context("Telegram: публикация документа")?;
            ensure!(
                parse(&msg).as_ref() == Some(&entry),
                "Telegram: неверное подтверждение загрузки"
            );
            Ok(msg.id())
        })?;
        self.catalog.entry(batch.id).or_default().push((id, entry));
        Ok(())
    }
    fn list(&mut self) -> Result<Vec<String>> {
        Ok(self
            .catalog
            .values()
            .filter(|v| complete(v))
            .flatten()
            .map(|(_, e)| e.name.clone())
            .collect())
    }
    fn delete(&mut self, name: &str) -> Result<()> {
        let client = &self.connection.client;
        let ids: Vec<_> = self
            .catalog
            .values()
            .filter(|v| complete(v))
            .flatten()
            .filter(|(_, e)| e.name == name)
            .collect();
        ensure!(
            ids.len() == 1,
            "Telegram: неоднозначное имя тома, удаление отменено"
        );
        let (id, entry) = ids[0];
        self.connection.run(Duration::from_secs(60), async {
            let msg = client
                .get_messages_by_id(self.peer, &[*id])
                .await?
                .into_iter()
                .flatten()
                .next()
                .context("Telegram: документ недоступен")?;
            ensure!(
                parse(&msg).as_ref() == Some(entry),
                "Telegram: документ изменён"
            );
            client
                .delete_messages(self.peer, &[*id])
                .await
                .context("Telegram: удаление тома")?;
            Ok(())
        })
    }
}

pub fn backups(dir: &Path, account: Uuid, folder: &str) -> Result<Vec<serde_json::Value>> {
    let drive = Drive::connect(dir, account, folder, None, true)?;
    let mut groups: Vec<_> = drive.catalog.values().filter(|v| complete(v)).collect();
    groups.sort_by_key(|v| std::cmp::Reverse(v[0].0));
    Ok(groups
        .into_iter()
        .map(|v| {
            let e = &v[0].1;
            serde_json::json!({"batch":e.batch.id,"name":v.iter().map(|(_,e)|&e.name).min(),
            "count":v.len(),"folder":e.folder,"bytes":v.iter().map(|(_,e)|e.size).sum::<u64>()})
        })
        .collect())
}

pub fn download(dir: &Path, account: Uuid, folder: &str, batch: Uuid) -> Result<PathBuf> {
    let drive = Drive::connect(dir, account, folder, None, true)?;
    let entries = drive
        .catalog
        .get(&batch)
        .filter(|v| complete(v))
        .context("Telegram: набор неполный или отсутствует")?;
    // Служба SYSTEM никогда не принимает путь записи от клиента.
    let root = dir.join("downloads");
    fs::create_dir_all(&root)?;
    let out = root.join(Uuid::new_v4().to_string());
    let tmp = out.with_extension("partial");
    fs::create_dir(&tmp)?;
    let client = &drive.connection.client;
    for (id, e) in entries {
        drive.connection.run(Duration::from_secs(6 * 3600), async {
            let msg = client
                .get_messages_by_id(drive.peer, &[*id])
                .await?
                .into_iter()
                .flatten()
                .next()
                .context("Telegram: том удалён")?;
            ensure!(parse(&msg).as_ref() == Some(e), "Telegram: том изменён");
            let media = msg.media().context("Telegram: нет документа")?;
            let mut chunks = client.iter_download(&media);
            let mut file = fs::File::create_new(tmp.join(&e.name))?;
            let mut hash = Sha256::new();
            let mut size = 0;
            while let Some(bytes) = chunks.next().await? {
                size += bytes.len() as u64;
                ensure!(size <= e.size, "Telegram: неверный размер");
                hash.update(&bytes);
                file.write_all(&bytes)?;
            }
            ensure!(
                size == e.size && format!("{:x}", hash.finalize()) == e.sha256,
                "Telegram: том повреждён"
            );
            file.sync_all()?;
            Ok(())
        })?;
    }
    fs::rename(tmp, &out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn interrupted_upload_resumes_at_first_unconfirmed_block() -> Result<()> {
        let path = std::env::temp_dir().join(format!("steady-{}.7z", Uuid::new_v4()));
        let bytes = vec![42u8; 1024 * 1024 + 15];
        fs::write(&path, &bytes)?;
        let upload = Upload::new(1)?;
        let entry = Entry {
            batch: upload.batch,
            folder: "".into(),
            name: "a.7z".into(),
            size: bytes.len() as u64,
            sha256: checksum(&path)?,
        };
        let rt = crate::util::runtime()?;
        let mut received = vec![];
        let mut calls = vec![];
        for attempt in 0..2 {
            let result = rt.block_on(upload.clone().big_file(&path, &entry, |part| {
                calls.push(part.file_part);
                let accepted = attempt > 0 || part.file_part == 0;
                if accepted {
                    received.extend(part.bytes)
                }
                std::future::ready(Ok(accepted))
            }));
            assert_eq!(result.is_ok(), attempt == 1);
        }
        assert_eq!(calls, [0, 1, 1, 2]);
        assert!(bytes == received);
        fs::remove_file(path)?;
        Ok(())
    }
    #[test]
    fn only_complete_batches_are_visible() {
        let batch = Upload::new(2).unwrap().batch;
        let a = Entry {
            batch,
            folder: "test".into(),
            name: "a.7z.001".into(),
            size: 1,
            sha256: "a".repeat(64),
        };
        let mut entries = vec![(1, a.clone())];
        assert!(!complete(&entries));
        entries.push((2, a));
        assert!(!complete(&entries));
        entries[1].1.name = "a.7z.002".into();
        assert!(complete(&entries));
        entries[1].1.folder = "other".into();
        assert!(!complete(&entries));
    }
    #[test]
    fn names_and_volumes() {
        for bad in [
            "../a.7z",
            "C:\\a.7z",
            "a.7z.partial",
            "a:stream.7z",
            "NUL.7z",
            "com1.7z",
        ] {
            assert!(!valid_name(bad))
        }
        assert!(valid_name("Учёт_20261220_001200_full.7z.001"));
        for (src, want) in [
            ("4g", "1900m"),
            ("100m", "100m"),
            ("1g", "1g"),
            ("", "1900m"),
        ] {
            let mut v = Some(src.into());
            limit_volume(&mut v);
            assert_eq!(v.as_deref(), Some(want));
        }
    }
}
