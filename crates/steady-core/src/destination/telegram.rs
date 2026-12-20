//! Приватный канал MTProto. Каталог восстанавливается из подписей документов и индекса TeleDrive Schema v3.
mod index;
mod login;
use super::Target;
use anyhow::{bail, ensure, Context, Result};
use grammers_client::{
    media::{Media, Uploaded},
    message::{InputMessage, Message},
    session::types::PeerRef,
    tl, Client,
};
use login::Connection;
pub use login::{cancel_login, finish, qr_poll, qr_start, start};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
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
    fn channel_id(&self) -> String {
        if self.peer.id.kind() == grammers_client::session::types::PeerKind::Channel {
            format!("-100{}", self.peer.id.bare_id_unchecked())
        } else {
            self.peer.id.to_string()
        }
    }
    /// Базовые записи TeleDrive для всех полных наборов каталога (без uploadedAt).
    fn our_files(&self, channel: &str) -> Vec<Value> {
        let mut batches: Vec<_> = self
            .catalog
            .values()
            .filter(|entries| complete(entries))
            .collect();
        batches.sort_by_key(|entries| entries.iter().map(|(id, _)| *id).min().unwrap_or(0));
        batches
            .into_iter()
            .filter_map(|entries| our_entry(entries, channel))
            .collect()
    }
    /// Обновляет индекс TeleDrive, сохраняя чужие записи.
    fn sync_index(&mut self) -> Result<bool> {
        self.sync_index_mode(false)
    }
    fn sync_all_index(&mut self) -> Result<bool> {
        self.sync_index_mode(true)
    }
    fn sync_index_mode(&mut self, all_folders: bool) -> Result<bool> {
        let channel = self.channel_id();
        let base = self.our_files(&channel);
        let mapped = index::mapped_folder(&self.folder);
        let now = chrono::Utc::now().timestamp_millis();
        let client = &self.connection.client;
        let peer = self.peer;
        self.connection.run(Duration::from_secs(180), async move {
            index::publish(client, peer, |files| {
                let desired = desired_entries(&base, files, now);
                let desired_ids: HashSet<String> = desired
                    .iter()
                    .filter_map(|f| f.get("id").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect();
                let is_ours = |file: &Value| {
                    let id = file.get("id").and_then(Value::as_str).unwrap_or("");
                    if !id.starts_with("steady:") {
                        return false;
                    }
                    if all_folders || desired_ids.contains(id) {
                        return true;
                    }
                    let path = file
                        .get("folderPath")
                        .and_then(Value::as_str)
                        .map(index::normalize_folder)
                        .unwrap_or_else(|| "/".into());
                    path == mapped
                };
                let existing: Vec<Value> =
                    files.iter().filter(|f| is_ours(f)).cloned().collect();
                if same_entries(&existing, &desired) {
                    return Ok(false);
                }
                files.retain(|f| !is_ours(f));
                files.extend(desired);
                Ok(true)
            })
            .await
        })
    }
}

fn our_entry(entries: &[(i32, Entry)], channel: &str) -> Option<Value> {
    let mut sorted = entries.to_vec();
    sorted.sort_by(|a, b| a.1.name.cmp(&b.1.name));
    let (first_id, first) = sorted.first()?;
    let mut value = json!({
        "id": format!("steady:{}", first.batch.id),
        "name": archive_name(&first.name),
        "size": sorted.iter().map(|(_, e)| e.size).sum::<u64>(),
        "mime": "application/x-7z-compressed",
        "folderPath": index::mapped_folder(&first.folder),
        "messageId": *first_id,
        "channelId": channel,
        "uploadedAt": 0,
        "starred": false,
        "trashed": false,
        "archived": false,
    });
    if sorted.len() > 1 {
        let segments: Vec<Value> = sorted
            .iter()
            .map(|(id, e)| json!({"messageId": id, "size": e.size}))
            .collect();
        value["segments"] = Value::Array(segments);
    } else {
        value["hash"] = Value::String(first.sha256.clone());
    }
    Some(value)
}

/// Слияние с существующей записью сохраняет поля TeleDrive (starred, trashed,
/// lastOpenedAt, неизвестные) и стабильный uploadedAt, чтобы индекс не переписывался
/// при каждом запуске задания.
fn merge_our_entry(mut base: Value, existing: Option<&Value>, now: i64) -> Value {
    let Some(prev) = existing.and_then(Value::as_object) else {
        if let Some(obj) = base.as_object_mut() {
            obj.insert("uploadedAt".into(), Value::from(now));
        }
        return base;
    };
    let Some(base_obj) = base.as_object() else {
        return base;
    };
    let mut out = prev.clone();
    for key in [
        "id",
        "name",
        "size",
        "mime",
        "folderPath",
        "messageId",
        "channelId",
    ] {
        if let Some(value) = base_obj.get(key) {
            out.insert(key.into(), value.clone());
        }
    }
    let uploaded = prev
        .get("uploadedAt")
        .filter(|v| v.as_f64().is_some_and(|n| n.is_finite() && n > 0.0))
        .cloned()
        .unwrap_or_else(|| Value::from(now));
    out.insert("uploadedAt".into(), uploaded);
    if let Some(segments) = base_obj.get("segments") {
        out.insert("segments".into(), segments.clone());
        out.remove("hash");
    } else if let Some(hash) = base_obj.get("hash") {
        out.insert("hash".into(), hash.clone());
        out.remove("segments");
    }
    Value::Object(out)
}

fn desired_entries(base: &[Value], existing: &[Value], now: i64) -> Vec<Value> {
    let by_id: HashMap<&str, &Value> = existing
        .iter()
        .filter_map(|f| Some((f.get("id")?.as_str()?, f)))
        .collect();
    base.iter()
        .cloned()
        .map(|entry| {
            let id = entry
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            merge_our_entry(entry, by_id.get(id.as_str()).copied(), now)
        })
        .collect()
}

fn same_entries(left: &[Value], right: &[Value]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut a: Vec<String> = left.iter().map(Value::to_string).collect();
    let mut b: Vec<String> = right.iter().map(Value::to_string).collect();
    a.sort();
    b.sort();
    a == b
}

fn is_encrypted(file: &Value) -> bool {
    file.get("enc")
        .and_then(|enc| enc.get("v"))
        .and_then(Value::as_f64)
        == Some(1.0)
}

fn archive_name(name: &str) -> String {
    if let Some((base, suffix)) = name.rsplit_once('.') {
        if suffix.len() >= 3 && suffix.bytes().all(|b| b.is_ascii_digit()) && base.ends_with(".7z") {
            return base.to_string();
        }
    }
    name.to_string()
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
    fn finish(&mut self) -> Result<()> {
        if let Err(err) = self.sync_index() {
            // Индекс TeleDrive — дополнительный каталог; сбой его записи не должен
            // отменять уже подтверждённую резервную копию и блокировать состояние.
            tracing::warn!("Telegram: индекс TeleDrive не обновлён: {err:#}");
        }
        Ok(())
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
        let ids: Vec<(i32, Entry)> = self
            .catalog
            .values()
            .filter(|v| complete(v))
            .flatten()
            .filter(|(_, e)| e.name == name)
            .cloned()
            .collect();
        ensure!(
            ids.len() == 1,
            "Telegram: неоднозначное имя тома, удаление отменено"
        );
        let (id, entry) = &ids[0];
        let id = *id;
        self.connection.run(Duration::from_secs(60), async {
            let msg = client
                .get_messages_by_id(self.peer, &[id])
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
                .delete_messages(self.peer, &[id])
                .await
                .context("Telegram: удаление тома")?;
            Ok(())
        })?;
        for entries in self.catalog.values_mut() {
            entries.retain(|(message_id, _)| *message_id != id);
        }
        Ok(())
    }
}

pub fn backups(dir: &Path, account: Uuid, folder: &str) -> Result<Vec<serde_json::Value>> {
    let drive = Drive::connect(dir, account, folder, None, true)?;
    let mut groups: Vec<_> = drive.catalog.values().filter(|v| complete(v)).collect();
    groups.sort_by_key(|v| std::cmp::Reverse(v[0].0));
    let mut items: Vec<Value> = groups
        .into_iter()
        .map(|v| {
            let e = &v[0].1;
            json!({"kind":"set","batch":e.batch.id,"name":v.iter().map(|(_,e)|&e.name).min(),
            "count":v.len(),"folder":e.folder,"bytes":v.iter().map(|(_,e)|e.size).sum::<u64>()})
        })
        .collect();
    let snapshot = match drive.connection.run(
        Duration::from_secs(180),
        index::discover(&drive.connection.client, drive.peer),
    ) {
        Ok(snapshot) => snapshot,
        Err(err) => {
            // Сбой общего индекса не должен скрывать собственные наборы SteadyBackup.
            tracing::warn!("Telegram: индекс TeleDrive не прочитан: {err:#}");
            None
        }
    };
    if let Some(snapshot) = snapshot {
        for file in &snapshot.files {
            let Some(id) = file.get("id").and_then(Value::as_str) else {
                continue;
            };
            if id.starts_with("steady:") || file.get("trashed").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let message_id = file.get("messageId").and_then(Value::as_i64).unwrap_or(0);
            if message_id <= 0 {
                continue; // виртуальная папка TeleDrive
            }
            let count = file
                .get("segments")
                .and_then(Value::as_array)
                .filter(|segments| !segments.is_empty())
                .map(|segments| segments.len())
                .unwrap_or(1);
            items.push(json!({
                "kind": "file",
                "file": id,
                "name": file.get("name").and_then(Value::as_str).unwrap_or("файл"),
                "folder": file.get("folderPath").and_then(Value::as_str).map(index::normalize_folder).unwrap_or_else(|| "/".into()),
                "bytes": file.get("size").and_then(Value::as_u64).unwrap_or(0),
                "count": count,
                "encrypted": is_encrypted(file),
            }));
        }
    }
    Ok(items)
}

fn safe_download_name(name: &str) -> String {
    let mut out: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    while out.ends_with([' ', '.']) {
        out.pop();
    }
    let stem = out.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let reserved = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        out.insert(0, '_');
    }
    while out.encode_utf16().count() > 200 {
        out.pop();
    }
    while out.ends_with([' ', '.']) {
        out.pop();
    }
    if out.is_empty() {
        "file".into()
    } else {
        out
    }
}

/// Скачивает файл, загруженный через TeleDrive, по его записи индекса.
pub fn download_file(dir: &Path, account: Uuid, file_id: &str) -> Result<PathBuf> {
    let (connection, peer) = Connection::load(dir, account)?;
    let snapshot = connection.run(
        Duration::from_secs(180),
        index::discover(&connection.client, peer),
    )?;
    let snapshot = snapshot.context("Telegram: индекс TeleDrive не найден")?;
    let file = snapshot
        .files
        .iter()
        .find(|f| f.get("id").and_then(Value::as_str) == Some(file_id))
        .context("Telegram: файл отсутствует в индексе TeleDrive")?;
    ensure!(
        !is_encrypted(file),
        "Telegram: файл зашифрован TeleDrive (TDE1), SteadyBackup не может его расшифровать"
    );
    let name = safe_download_name(file.get("name").and_then(Value::as_str).unwrap_or("file"));
    let size = file
        .get("size")
        .and_then(Value::as_u64)
        .filter(|size| *size > 0)
        .context("Telegram: повреждён размер файла TeleDrive")?;
    let primary = file
        .get("messageId")
        .and_then(Value::as_i64)
        .and_then(|id| i32::try_from(id).ok())
        .filter(|id| *id > 0)
        .context("Telegram: у файла нет сообщения")?;
    let parts: Vec<(i32, u64)> = match file.get("segments") {
        None | Some(Value::Null) => vec![(primary, size)],
        Some(Value::Array(segments)) if segments.is_empty() => vec![(primary, size)],
        Some(Value::Array(segments)) => {
            let mut parts = Vec::with_capacity(segments.len());
            let mut seen = HashSet::new();
            let mut total = 0u64;
            for segment in segments {
                let id = segment
                    .get("messageId")
                    .and_then(Value::as_i64)
                    .and_then(|id| i32::try_from(id).ok())
                    .filter(|id| *id > 0)
                    .context("Telegram: повреждены сегменты файла TeleDrive")?;
                let part_size = segment
                    .get("size")
                    .and_then(Value::as_u64)
                    .filter(|size| *size > 0)
                    .context("Telegram: повреждены сегменты файла TeleDrive")?;
                ensure!(
                    seen.insert(id),
                    "Telegram: повреждены сегменты файла TeleDrive"
                );
                total = total
                    .checked_add(part_size)
                    .context("Telegram: слишком большой размер файла TeleDrive")?;
                parts.push((id, part_size));
            }
            ensure!(!parts.is_empty(), "Telegram: повреждены сегменты файла TeleDrive");
            ensure!(
                parts[0].0 == primary,
                "Telegram: повреждены сегменты файла TeleDrive"
            );
            ensure!(
                total == size,
                "Telegram: размер файла не совпадает с сегментами"
            );
            parts
        }
        Some(_) => bail!("Telegram: повреждены сегменты файла TeleDrive"),
    };
    let expected_hash = match file.get("hash") {
        None | Some(Value::Null) => None,
        Some(Value::String(hash))
            if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Some(hash.to_ascii_lowercase())
        }
        Some(_) => bail!("Telegram: повреждена контрольная сумма файла TeleDrive"),
    };
    // Служба SYSTEM никогда не принимает путь записи от клиента.
    let root = dir.join("downloads");
    fs::create_dir_all(&root)?;
    let out = root.join(Uuid::new_v4().to_string());
    let tmp = out.with_extension("partial");
    fs::create_dir(&tmp)?;
    let client = &connection.client;
    let result = connection.run(Duration::from_secs(6 * 3600), async {
        let mut target_file = fs::File::create_new(tmp.join(&name))?;
        let mut total = 0u64;
        let mut hash = Sha256::new();
        for (id, expected) in &parts {
            let msg = client
                .get_messages_by_id(peer, &[*id])
                .await?
                .into_iter()
                .flatten()
                .next()
                .context("Telegram: сегмент файла удалён")?;
            let media = msg.media().context("Telegram: нет документа")?;
            let Media::Document(doc) = &media else {
                bail!("Telegram: сегмент файла не является документом");
            };
            ensure!(
                doc.size().map(|s| s as u64) == Some(*expected),
                "Telegram: неверный размер документа"
            );
            let mut chunks = client.iter_download(&media);
            let mut part = 0u64;
            while let Some(bytes) = chunks.next().await? {
                part += bytes.len() as u64;
                ensure!(part <= *expected, "Telegram: неверный размер сегмента");
                total += bytes.len() as u64;
                hash.update(&bytes);
                target_file.write_all(&bytes)?;
            }
            ensure!(part == *expected, "Telegram: неверный размер сегмента");
        }
        ensure!(total == size, "Telegram: неверный размер файла");
        if let Some(expected) = &expected_hash {
            ensure!(
                format!("{:x}", hash.finalize()) == *expected,
                "Telegram: файл повреждён"
            );
        }
        target_file.sync_all()?;
        Ok(())
    });
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, &out) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err.into());
    }
    Ok(out.join(name))
}

/// Делает канал хранилища видимым для TeleDrive: переименовывает собственный
/// канал в `TeleDrive Storage` (если такого канала ещё нет) и записывает индекс.
pub fn enable_compat(dir: &Path, account: Uuid, _folder: &str) -> Result<Value> {
    let (connection, peer) = Connection::load(dir, account)?;
    let client = &connection.client;
    let raw_id = peer.id.bare_id_unchecked();
    let (channels, complete) = connection.run(Duration::from_secs(60), async {
        Ok::<_, anyhow::Error>(login::dialog_channels(client).await)
    })?;
    if !complete {
        bail!("Telegram: не удалось проверить список чатов Telegram");
    }
    let own = channels
        .iter()
        .find(|c| c.id == raw_id && c.creator)
        .context("Telegram: канал недоступен")?;
    if !login::is_storage_title(&own.title) {
        if let Some(other) = channels
            .iter()
            .find(|c| c.id != raw_id && c.is_own_private() && login::is_storage_title(&c.title))
        {
            anyhow::bail!(
                "Telegram: в аккаунте уже есть канал TeleDrive Storage (ID {}). Подключите его при настройке хранилища.",
                other.id
            );
        }
        connection.run(Duration::from_secs(60), async move {
            let channel: tl::enums::InputChannel = peer.into();
            client
                .invoke(&tl::functions::channels::EditTitle {
                    channel,
                    title: login::STORAGE_TITLE.into(),
                })
                .await
                .context("Telegram: переименование канала")?;
            Ok(())
        })?;
    }
    // Полный обход канала индексирует наборы во всех папках хранилища, не только в корне.
    let mut drive = Drive::connect(dir, account, "", None, true)?;
    let updated = drive.sync_all_index()?;
    Ok(json!({"channel": drive.channel_id(), "title": login::STORAGE_TITLE, "updated": updated}))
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
    let result: Result<()> = (|| {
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
        Ok(())
    })();
    if let Err(err) = result {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, &out) {
        let _ = fs::remove_dir_all(&tmp);
        return Err(err.into());
    }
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
    #[test]
    fn archive_names_strip_volume_suffix() {
        assert_eq!(
            archive_name("Учёт_20261220_001200_full.7z.001"),
            "Учёт_20261220_001200_full.7z"
        );
        assert_eq!(
            archive_name("Учёт_20261220_001200_full.7z"),
            "Учёт_20261220_001200_full.7z"
        );
        assert_eq!(archive_name("a.7z.partial"), "a.7z.partial");
        assert_eq!(archive_name("a.7z.7"), "a.7z.7");
    }
    #[test]
    fn index_entries_are_stable_and_preserve_teledrive_fields() {
        let entry = |batch: Batch, folder: &str, name: &str, size: u64| Entry {
            batch,
            folder: folder.into(),
            name: name.into(),
            size,
            sha256: "c".repeat(64),
        };
        let multi = Upload::new(2).unwrap().batch;
        let entries = vec![
            (12, entry(multi, "Хранилище/Задание", "set.7z.002", 200)),
            (11, entry(multi, "Хранилище/Задание", "set.7z.001", 100)),
        ];
        let base = our_entry(&entries, "-100123").unwrap();
        assert_eq!(base["id"], format!("steady:{}", multi.id));
        assert_eq!(base["name"], "set.7z");
        assert_eq!(base["size"], 300);
        assert_eq!(base["folderPath"], "/SteadyBackup/Хранилище/Задание");
        assert_eq!(base["messageId"], 11);
        assert_eq!(base["segments"][0], json!({"messageId": 11, "size": 100}));
        assert_eq!(base["segments"][1], json!({"messageId": 12, "size": 200}));
        assert!(base.get("hash").is_none());

        let mut existing = base.clone();
        existing["uploadedAt"] = json!(1700000000000i64);
        existing["starred"] = json!(true);
        existing["lastOpenedAt"] = json!(1700000000123i64);
        existing["custom"] = json!({"x": 1});
        let merged = merge_our_entry(base.clone(), Some(&existing), 1800000000000);
        assert_eq!(merged["uploadedAt"], 1700000000000i64);
        assert_eq!(merged["starred"], true);
        assert_eq!(merged["lastOpenedAt"], 1700000000123i64);
        assert_eq!(merged["custom"]["x"], 1);
        assert!(same_entries(
            &[existing.clone(), merged.clone()],
            &[merged.clone(), existing.clone()]
        ));
        let desired = desired_entries(
            std::slice::from_ref(&base),
            std::slice::from_ref(&existing),
            1800000000000,
        );
        assert_eq!(desired[0]["uploadedAt"], 1700000000000i64);
        assert!(!same_entries(&desired, std::slice::from_ref(&base)));

        let single = Upload::new(1).unwrap().batch;
        let single_base = our_entry(
            &[(21, entry(single, "f", "one.7z", 5))],
            "-100123",
        )
        .unwrap();
        assert!(single_base.get("segments").is_none());
        assert_eq!(single_base["hash"], "c".repeat(64));
        let stale = json!({
            "id": single_base["id"],
            "uploadedAt": 5,
            "segments": [{"messageId": 1, "size": 1}],
            "hash": "old"
        });
        let upgraded = merge_our_entry(single_base.clone(), Some(&stale), 99);
        assert!(upgraded.get("segments").is_none());
        assert_eq!(upgraded["hash"], "c".repeat(64));
        let fresh = merge_our_entry(single_base, None, 1234);
        assert_eq!(fresh["uploadedAt"], 1234);
    }
    #[test]
    fn encrypted_flag_matches_teledrive() {
        assert!(is_encrypted(&json!({"enc": {"v": 1}})));
        assert!(!is_encrypted(&json!({"enc": {"v": 2}})));
        assert!(!is_encrypted(&json!({"enc": null})));
        assert!(!is_encrypted(&json!({})));
    }
}
