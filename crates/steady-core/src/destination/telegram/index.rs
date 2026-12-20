//! Совместимость с каталогом TeleDrive Schema v3.
//!
//! TeleDrive хранит список файлов в обычных сообщениях канала с текстом
//! `teledrive_index gz:<base64(gzip(json))>` (или несжатым JSON). Манифест —
//! часть с `chunkIndex = 0`: она содержит `savedAt` и `chunkMsgIds` — ID
//! остальных частей по порядку, — и закрепляется в канале. Файлы TeleDrive
//! (`TeleFile`) описывают документы Telegram, виртуальные папки и составные
//! файлы из нескольких сообщений (`segments`).
//!
//! Здесь только формат и чтение/запись индекса; архивные тома SteadyBackup
//! остаются обычными документами со своей подписью `SteadyBackup/1`, а в
//! индекс добавляется по одной записи на полный набор. Чужие записи и
//! неизвестные поля сохраняются без изменений.

use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{read::GzDecoder, write::GzEncoder, Compression};
use grammers_client::{message::{InputMessage, Message}, session::types::PeerRef, tl, Client};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

pub const MARKER: &str = "teledrive_index";
const GZ_PREFIX: &str = "teledrive_index gz:";
const VERSION: i64 = 3;
const TEXT_LIMIT: usize = 4096;
const PACK_TARGET: usize = 3900;
const FILE_CAP: usize = 60;
const JSON_LIMIT: u64 = 32 * 1024 * 1024;
const KNOWN_FIELDS: &[&str] = &[
    "teledrive_index",
    "version",
    "chunkIndex",
    "totalChunks",
    "savedAt",
    "chunkMsgIds",
    "e2ee",
    "files",
];

/// Разобранная часть индекса TeleDrive.
#[derive(Clone, Debug)]
pub struct Parsed {
    pub msg_id: i32,
    pub edited_at: i64,
    #[allow(dead_code)]
    pub version: i64,
    pub chunk_index: i64,
    pub total_chunks: i64,
    pub saved_at: Option<i64>,
    pub chunk_msg_ids: Option<Vec<i32>>,
    pub e2ee: Option<Value>,
    pub files: Vec<Value>,
    extra: Map<String, Value>,
}

/// Текущий индекс канала.
#[derive(Clone, Debug)]
pub struct Snapshot {
    /// Записи `TeleFile` в порядке слияния частей.
    pub files: Vec<Value>,
    /// ID сообщений индекса: манифест первым, затем части по порядку.
    pub ids: Vec<i32>,
    pub saved_at: i64,
    pub e2ee: Option<Value>,
    extra: Map<String, Value>,
}

/// Нормализует виртуальный путь так же, как TeleDrive (`normalizeFolderPath`).
pub fn normalize_folder(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        "/".into()
    } else {
        format!("/{}", parts.join("/"))
    }
}

/// Путь в индексе TeleDrive для логической подпапки хранилища SteadyBackup.
pub fn mapped_folder(folder: &str) -> String {
    let normalized = normalize_folder(folder);
    if normalized == "/" {
        "/SteadyBackup".into()
    } else {
        format!("/SteadyBackup{normalized}")
    }
}

pub fn is_manifest(chunk: &Parsed) -> bool {
    if chunk.chunk_index != 0 || chunk.saved_at.is_none() {
        return false;
    }
    let Some(ids) = &chunk.chunk_msg_ids else {
        return false;
    };
    if ids.len() as i64 != chunk.total_chunks - 1 {
        return false;
    }
    let mut unique = HashSet::new();
    ids.iter().all(|id| *id > 0 && unique.insert(*id))
}

fn decode_text(text: &str) -> Option<String> {
    if !text.contains(MARKER) {
        return None;
    }
    if let Some(encoded) = text.strip_prefix(GZ_PREFIX) {
        let compressed = STANDARD.decode(encoded.trim()).ok()?;
        let mut decoder = GzDecoder::new(&compressed[..]).take(JSON_LIMIT);
        let mut json = String::new();
        decoder.read_to_string(&mut json).ok()?;
        Some(json)
    } else {
        Some(text.to_string())
    }
}

fn non_empty_str(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value >= i64::MIN as f64 && value <= i64::MAX as f64 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

/// Нормализует метаданные E2EE-хранилища TeleDrive (`parseRemoteVaultMetadata`).
/// Неизвестные поля отбрасываются, как это делает TeleDrive при чтении индекса.
fn parse_e2ee(value: &Value) -> Option<Value> {
    let obj = value.as_object()?;
    let v = obj
        .get("v")
        .and_then(Value::as_f64)
        .filter(|v| *v == 1.0 || *v == 2.0)? as i64;
    if !["vaultId", "saltB64", "canaryIvB64", "canaryCtB64"]
        .iter()
        .all(|key| non_empty_str(obj.get(*key)))
    {
        return None;
    }
    let mode = match obj.get("mode").and_then(Value::as_str) {
        Some(mode @ ("auto" | "passphrase")) => mode,
        _ if v == 1 => "passphrase",
        _ => return None,
    };
    let account_key = if mode == "auto" {
        let key = obj.get("accountKeyB64")?.as_str().filter(|s| !s.is_empty())?;
        Some(key)
    } else {
        None
    };
    let updated_at = obj
        .get("updatedAt")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);
    let mut out = Map::new();
    out.insert("v".into(), Value::from(v));
    for key in ["vaultId", "saltB64", "canaryIvB64", "canaryCtB64"] {
        out.insert(key.into(), obj.get(key)?.clone());
    }
    out.insert("mode".into(), Value::from(mode));
    if let Some(key) = account_key {
        out.insert("accountKeyB64".into(), Value::from(key));
    }
    if let Some(encrypt) = obj.get("encryptNewUploads").and_then(Value::as_bool) {
        out.insert("encryptNewUploads".into(), Value::Bool(encrypt));
    }
    out.insert("updatedAt".into(), number_value(updated_at));
    Some(Value::Object(out))
}

/// Разбирает текст сообщения индекса. Некорректные части пропускаются.
pub fn parse_chunk(text: &str, msg_id: i32, edited_at: i64) -> Option<Parsed> {
    if msg_id <= 0 {
        return None;
    }
    let json = decode_text(text)?;
    let value: Value = serde_json::from_str(&json).ok()?;
    let obj = value.as_object()?;
    if obj.get("teledrive_index") != Some(&Value::Bool(true)) {
        return None;
    }
    let chunk_index = obj.get("chunkIndex")?.as_i64()?;
    let total_chunks = obj.get("totalChunks")?.as_i64()?;
    if total_chunks <= 0 || chunk_index < 0 || chunk_index >= total_chunks {
        return None;
    }
    let raw_files = obj.get("files")?.as_array()?;
    // TeleDrive отбрасывает записи без непустого строкового id и нормализует путь.
    let files = raw_files
        .iter()
        .filter_map(|f| {
            let mut file = f.as_object()?.clone();
            let id = file.get("id")?.as_str()?;
            if id.is_empty() {
                return None;
            }
            let normalized = file
                .get("folderPath")
                .and_then(Value::as_str)
                .map(normalize_folder)
                .unwrap_or_else(|| "/".into());
            file.insert("folderPath".into(), Value::String(normalized));
            Some(Value::Object(file))
        })
        .collect();
    let saved_at = obj
        .get("savedAt")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|v| v as i64);
    let chunk_msg_ids = obj.get("chunkMsgIds").and_then(|v| {
        let arr = v.as_array()?;
        arr.iter()
            .map(|item| {
                let n = item.as_i64()?;
                i32::try_from(n).ok().filter(|n| *n > 0)
            })
            .collect::<Option<Vec<i32>>>()
    });
    let e2ee = if chunk_index == 0 {
        obj.get("e2ee").and_then(parse_e2ee)
    } else {
        None
    };
    let version = obj
        .get("version")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v as i64)
        .unwrap_or(1);
    let extra = obj
        .iter()
        .filter(|(k, _)| !KNOWN_FIELDS.contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    Some(Parsed {
        msg_id,
        edited_at,
        version,
        chunk_index,
        total_chunks,
        saved_at,
        chunk_msg_ids,
        e2ee,
        files,
        extra,
    })
}

#[derive(Serialize)]
struct OutChunk<'a> {
    teledrive_index: bool,
    version: i64,
    #[serde(rename = "chunkIndex")]
    chunk_index: i64,
    #[serde(rename = "totalChunks")]
    total_chunks: i64,
    #[serde(rename = "savedAt", skip_serializing_if = "Option::is_none")]
    saved_at: Option<i64>,
    #[serde(rename = "chunkMsgIds", skip_serializing_if = "Option::is_none")]
    chunk_msg_ids: Option<&'a [i32]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    e2ee: Option<&'a Value>,
    files: &'a [Value],
    #[serde(flatten)]
    extra: Map<String, Value>,
}

fn serialize_out(chunk: &OutChunk) -> Result<String> {
    let json = serde_json::to_vec(chunk)?;
    let mut encoder = GzEncoder::new(Vec::new(), Compression::new(6));
    encoder.write_all(&json)?;
    let compressed = encoder.finish()?;
    Ok(format!("{GZ_PREFIX}{}", STANDARD.encode(compressed)))
}

fn checked_text(chunk: &OutChunk) -> Result<String> {
    let text = serialize_out(chunk)?;
    if text.len() > TEXT_LIMIT {
        bail!("Telegram: запись индекса TeleDrive не помещается в сообщение");
    }
    Ok(text)
}

fn probe_len(files: &[Value]) -> Result<usize> {
    let chunk = OutChunk {
        teledrive_index: true,
        version: VERSION,
        chunk_index: 1,
        total_chunks: 9999,
        saved_at: Some(1),
        chunk_msg_ids: None,
        e2ee: None,
        files,
        extra: Map::new(),
    };
    Ok(serialize_out(&chunk)?.len())
}

/// Раскладывает записи по частям с учётом лимита Telegram и лимита TeleDrive.
/// Манифест (часть 0) отправляется отдельно и файлов не содержит.
pub fn pack_files(files: &[Value]) -> Result<Vec<Vec<Value>>> {
    let mut parts: Vec<Vec<Value>> = Vec::new();
    let mut current: Vec<Value> = Vec::new();
    for file in files {
        if current.len() >= FILE_CAP {
            parts.push(std::mem::take(&mut current));
        }
        current.push(file.clone());
        if current.len() > 1 && probe_len(&current)? > PACK_TARGET {
            let last = current.pop().expect("часть не пуста");
            parts.push(std::mem::take(&mut current));
            current.push(last);
        }
    }
    if !current.is_empty() {
        parts.push(current);
    }
    for part in &parts {
        let chunk = OutChunk {
            teledrive_index: true,
            version: VERSION,
            chunk_index: 1,
            total_chunks: 9999,
            saved_at: Some(1),
            chunk_msg_ids: None,
            e2ee: None,
            files: part,
            extra: Map::new(),
        };
        checked_text(&chunk)?;
    }
    Ok(parts)
}

fn message_parsed(msg: &grammers_client::message::Message) -> Option<Parsed> {
    let text = msg.text();
    if !text.contains(MARKER) {
        return None;
    }
    let edited_at = msg
        .edit_date()
        .map(|t| t.as_second() * 1000)
        .unwrap_or_else(|| msg.date().as_second() * 1000);
    parse_chunk(text, msg.id(), edited_at)
}

fn merge_files(chunks: &[Parsed]) -> Vec<Value> {
    let mut order: Vec<String> = Vec::new();
    let mut by_id: HashMap<String, Value> = HashMap::new();
    for chunk in chunks {
        for file in &chunk.files {
            let Some(id) = file.get("id").and_then(Value::as_str) else {
                continue;
            };
            if !by_id.contains_key(id) {
                order.push(id.to_string());
            }
            by_id.insert(id.to_string(), file.clone());
        }
    }
    order
        .into_iter()
        .filter_map(|id| by_id.remove(&id))
        .collect()
}

/// `epochTimestamp` из TeleDrive: максимальный `savedAt`, иначе время правки.
fn epoch_timestamp(chunks: &[Parsed]) -> i64 {
    let saved = chunks.iter().filter_map(|c| c.saved_at).max().unwrap_or(0);
    if saved > 0 {
        saved
    } else {
        chunks.iter().map(|c| c.edited_at).max().unwrap_or(0)
    }
}

/// Делит части на эпохи записи по возрастанию ID сообщений
/// (`splitChunksIntoEpochs` из TeleDrive).
fn split_epochs(mut chunks: Vec<Parsed>) -> Vec<Vec<Parsed>> {
    chunks.sort_by_key(|c| c.msg_id);
    let mut epochs: Vec<Vec<Parsed>> = Vec::new();
    let mut current: Vec<Parsed> = Vec::new();
    let mut max_chunk_idx: i64 = -1;
    let mut seen: HashSet<i64> = HashSet::new();
    let flush = |current: &mut Vec<Parsed>,
                 max_chunk_idx: &mut i64,
                 seen: &mut HashSet<i64>,
                 epochs: &mut Vec<Vec<Parsed>>| {
        if !current.is_empty() {
            epochs.push(std::mem::take(current));
        }
        *max_chunk_idx = -1;
        seen.clear();
    };
    for chunk in chunks {
        if current.is_empty() {
            max_chunk_idx = chunk.chunk_index;
            seen.insert(chunk.chunk_index);
            current.push(chunk);
            continue;
        }
        let head = &current[0];
        let same_total = head.total_chunks == chunk.total_chunks;
        let same_saved = head.saved_at.is_some()
            && chunk.saved_at.is_some()
            && head.saved_at == chunk.saved_at;
        let saved_conflict = head.saved_at.is_some()
            && chunk.saved_at.is_some()
            && head.saved_at != chunk.saved_at;
        // Манифест, отправленный после частей (copy-on-write), завершает эпоху.
        let trailing_commit = same_total
            && chunk.chunk_index == 0
            && !seen.contains(&0)
            && max_chunk_idx > 0
            && same_saved;
        if trailing_commit {
            current.push(chunk);
            flush(&mut current, &mut max_chunk_idx, &mut seen, &mut epochs);
            continue;
        }
        if !same_total
            || saved_conflict
            || seen.contains(&chunk.chunk_index)
            || chunk.chunk_index <= max_chunk_idx
        {
            flush(&mut current, &mut max_chunk_idx, &mut seen, &mut epochs);
        }
        max_chunk_idx = max_chunk_idx.max(chunk.chunk_index);
        seen.insert(chunk.chunk_index);
        current.push(chunk);
    }
    flush(&mut current, &mut max_chunk_idx, &mut seen, &mut epochs);
    epochs
}

fn coherent_epoch(chunks: &[Parsed]) -> Option<Vec<Parsed>> {
    let total = chunks.first()?.total_chunks;
    if total <= 0 || chunks.len() as i64 != total {
        return None;
    }
    let mut by_index: HashMap<i64, &Parsed> = HashMap::new();
    for chunk in chunks {
        if chunk.total_chunks != total || by_index.insert(chunk.chunk_index, chunk).is_some() {
            return None;
        }
    }
    (0..total)
        .map(|i| by_index.get(&i).map(|c| (*c).clone()))
        .collect()
}

/// `coherentFromParsed` из TeleDrive: самая свежая полная эпоха без манифеста.
fn legacy_snapshot(parsed: &HashMap<i32, Parsed>) -> Option<Snapshot> {
    let mut groups: HashMap<i64, Vec<Parsed>> = HashMap::new();
    for chunk in parsed.values() {
        // Манифест не должен собираться как «старый» набор частей.
        if chunk.chunk_index == 0 && chunk.chunk_msg_ids.is_some() {
            continue;
        }
        groups
            .entry(chunk.total_chunks)
            .or_default()
            .push(chunk.clone());
    }
    let mut best: Option<(i32, i32, Snapshot)> = None;
    for (_, chunks) in groups {
        let epochs = split_epochs(chunks);
        let ordered = epochs.iter().rev().find_map(|epoch| coherent_epoch(epoch));
        let Some(ordered) = ordered else {
            continue;
        };
        let stamp = epoch_timestamp(&ordered);
        let max_id = ordered.iter().map(|c| c.msg_id).max().unwrap_or(0);
        let min_id = ordered.iter().map(|c| c.msg_id).min().unwrap_or(0);
        let candidate = Snapshot {
            files: merge_files(&ordered),
            ids: ordered.iter().map(|c| c.msg_id).collect(),
            saved_at: stamp,
            e2ee: ordered.first().and_then(|c| c.e2ee.clone()),
            extra: ordered.first().map(|c| c.extra.clone()).unwrap_or_default(),
        };
        if best
            .as_ref()
            .is_none_or(|(max, min, _)| (max_id, min_id) > (*max, *min))
        {
            best = Some((max_id, min_id, candidate));
        }
    }
    best.map(|(_, _, snapshot)| snapshot)
}

const INITIAL_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const MANIFEST_FETCH_TIMEOUT: Duration = Duration::from_secs(5);
const SEARCH_BUDGET: Duration = Duration::from_secs(15);
const HISTORY_BUDGET: Duration = Duration::from_secs(30);
const SEARCH_MAX_PAGES: usize = 20;
const HISTORY_MAX_MESSAGES: usize = 10_000;
const MAX_MANIFEST_ATTEMPTS: usize = 3;

#[derive(Default)]
struct Scan {
    parsed: HashMap<i32, Parsed>,
    seen: HashSet<i32>,
    saw_marker: bool,
    fetch_succeeded: bool,
    fetch_failed: bool,
    timed_out: bool,
    scan_failed: bool,
    history_truncated: bool,
    pinned_len: usize,
    recent_len: usize,
    recent_min_id: Option<i32>,
    manifest_rounds: HashMap<i32, u8>,
}

fn add_message(scan: &mut Scan, msg: &Message) {
    let id = msg.id();
    if id <= 0 {
        return;
    }
    scan.seen.insert(id);
    if !msg.text().contains(MARKER) {
        return;
    }
    scan.saw_marker = true;
    if let Some(chunk) = message_parsed(msg) {
        scan.parsed.insert(id, chunk);
    }
}

fn is_timeout_error(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}").to_ascii_lowercase();
    text.contains("timeout") || text.contains("timed out") || text.contains("time out")
}

async fn fetch_pinned(client: &Client, peer: PeerRef) -> Result<Vec<Message>> {
    let result = tokio::time::timeout(INITIAL_FETCH_TIMEOUT, async {
        let mut iter = client
            .search_messages(peer)
            .filter(tl::enums::MessagesFilter::InputMessagesFilterPinned)
            .limit(100);
        let mut out = Vec::new();
        while let Some(msg) = iter
            .next()
            .await
            .context("Telegram: чтение закреплённых сообщений")?
        {
            out.push(msg);
        }
        Ok::<_, anyhow::Error>(out)
    })
    .await;
    match result {
        Ok(value) => value,
        Err(_) => bail!("Telegram: превышено время ожидания чтения закреплённых сообщений"),
    }
}

async fn fetch_recent(client: &Client, peer: PeerRef) -> Result<Vec<Message>> {
    let result = tokio::time::timeout(INITIAL_FETCH_TIMEOUT, async {
        let mut iter = client.iter_messages(peer).limit(100);
        let mut out = Vec::new();
        while let Some(msg) = iter
            .next()
            .await
            .context("Telegram: чтение последних сообщений")?
        {
            out.push(msg);
        }
        Ok::<_, anyhow::Error>(out)
    })
    .await;
    match result {
        Ok(value) => value,
        Err(_) => bail!("Telegram: превышено время ожидания чтения последних сообщений"),
    }
}

async fn scan_search(client: &Client, peer: PeerRef, scan: &mut Scan) -> Option<Snapshot> {
    let deadline = Instant::now() + SEARCH_BUDGET;
    let mut offset = 0i32;
    for _ in 0..SEARCH_MAX_PAGES {
        if Instant::now() >= deadline {
            scan.timed_out = true;
            break;
        }
        let mut search = client.search_messages(peer).query(MARKER).limit(100);
        if offset > 0 {
            search = search.offset_id(offset);
        }
        let page = tokio::time::timeout(INITIAL_FETCH_TIMEOUT, async {
            let mut out = Vec::new();
            while let Some(msg) = search
                .next()
                .await
                .context("Telegram: поиск индекса TeleDrive")?
            {
                out.push(msg);
            }
            Ok::<_, anyhow::Error>(out)
        })
        .await;
        let page = match page {
            Ok(Ok(page)) => page,
            Ok(Err(err)) => {
                if is_timeout_error(&err) {
                    scan.timed_out = true;
                }
                scan.scan_failed = true;
                tracing::warn!("Telegram: поиск индекса TeleDrive не удался: {err:#}");
                break;
            }
            Err(_) => {
                scan.timed_out = true;
                scan.scan_failed = true;
                tracing::warn!("Telegram: поиск индекса TeleDrive превысил время ожидания");
                break;
            }
        };
        if page.is_empty() {
            break;
        }
        let before = scan.seen.len();
        for msg in &page {
            add_message(scan, msg);
        }
        let ids: Vec<i32> = page.iter().map(Message::id).filter(|id| *id > 0).collect();
        let Some(&next_offset) = ids.iter().min() else {
            break;
        };
        if scan.seen.len() == before && offset > 0 && next_offset >= offset {
            break;
        }
        offset = next_offset;
        if let Some(snapshot) = evaluate(client, peer, scan).await {
            return Some(snapshot);
        }
    }
    if Instant::now() >= deadline {
        scan.timed_out = true;
    }
    None
}

async fn scan_history(client: &Client, peer: PeerRef, scan: &mut Scan) -> Option<Snapshot> {
    let deadline = Instant::now() + HISTORY_BUDGET;
    let mut history_offset = scan.recent_min_id.unwrap_or(0);
    let mut scanned = scan.seen.len();
    let mut reached_end = false;
    while scanned < HISTORY_MAX_MESSAGES && Instant::now() < deadline {
        let mut iter = client.iter_messages(peer).limit(100);
        if history_offset > 0 {
            iter = iter.offset_id(history_offset);
        }
        let page = tokio::time::timeout(INITIAL_FETCH_TIMEOUT, async {
            let mut out = Vec::new();
            while let Some(msg) = iter
                .next()
                .await
                .context("Telegram: чтение истории канала")?
            {
                out.push(msg);
            }
            Ok::<_, anyhow::Error>(out)
        })
        .await;
        let page = match page {
            Ok(Ok(page)) => page,
            Ok(Err(err)) => {
                if is_timeout_error(&err) {
                    scan.timed_out = true;
                }
                scan.scan_failed = true;
                tracing::warn!("Telegram: чтение истории канала не удалось: {err:#}");
                break;
            }
            Err(_) => {
                scan.timed_out = true;
                scan.scan_failed = true;
                tracing::warn!("Telegram: чтение истории канала превысило время ожидания");
                break;
            }
        };
        if page.is_empty() {
            reached_end = true;
            break;
        }
        let fresh: Vec<&Message> = page
            .iter()
            .filter(|msg| {
                let id = msg.id();
                id > 0 && !scan.seen.contains(&id)
            })
            .collect();
        if fresh.is_empty() {
            reached_end = true;
            break;
        }
        let fresh_ids: Vec<i32> = fresh.iter().map(|msg| msg.id()).collect();
        let Some(&next_offset) = fresh_ids.iter().min() else {
            reached_end = true;
            break;
        };
        let before = scan.seen.len();
        for msg in fresh {
            add_message(scan, msg);
        }
        scanned += scan.seen.len() - before;
        if history_offset > 0 && next_offset >= history_offset {
            reached_end = true;
            break;
        }
        history_offset = next_offset;
        if let Some(snapshot) = evaluate(client, peer, scan).await {
            return Some(snapshot);
        }
        if page.len() < 100 {
            reached_end = true;
            break;
        }
    }
    if Instant::now() >= deadline {
        scan.timed_out = true;
    }
    scan.history_truncated = !reached_end && scanned >= HISTORY_MAX_MESSAGES;
    None
}

struct ManifestCandidate {
    chunk0: Parsed,
    ids: Vec<i32>,
    saved_at: i64,
    max_id: i32,
}

fn candidates(parsed: &HashMap<i32, Parsed>) -> (Vec<ManifestCandidate>, Option<Snapshot>) {
    let mut manifests: Vec<ManifestCandidate> = parsed
        .values()
        .filter(|chunk| is_manifest(chunk))
        .map(|chunk| ManifestCandidate {
            chunk0: chunk.clone(),
            ids: chunk.chunk_msg_ids.clone().unwrap_or_default(),
            saved_at: chunk.saved_at.unwrap_or(0),
            max_id: chunk.msg_id,
        })
        .collect();
    manifests.sort_by_key(|m| std::cmp::Reverse((m.saved_at, m.max_id)));
    (manifests, legacy_snapshot(parsed))
}

async fn fetch_chunks(client: &Client, peer: PeerRef, scan: &mut Scan, ids: &[i32]) {
    let missing: Vec<i32> = ids
        .iter()
        .copied()
        .filter(|id| !scan.seen.contains(id))
        .collect();
    for batch in missing.chunks(100) {
        // Ошибка или таймаут одной пачки не должны прерывать обнаружение:
        // манифест может остаться частичным, и тогда discover вернёт ошибку.
        match tokio::time::timeout(
            MANIFEST_FETCH_TIMEOUT,
            client.get_messages_by_id(peer, batch),
        )
        .await
        {
            Ok(Ok(messages)) => {
                for msg in messages.into_iter().flatten() {
                    add_message(scan, &msg);
                }
            }
            Ok(Err(err)) => {
                tracing::warn!("Telegram: не удалось прочитать части индекса TeleDrive: {err}");
            }
            Err(_) => {
                tracing::warn!("Telegram: чтение частей индекса TeleDrive превысило время ожидания");
            }
        }
    }
}

fn snapshot_from_ordered(ordered: &[Parsed]) -> Snapshot {
    let manifest = ordered.first();
    Snapshot {
        files: merge_files(ordered),
        ids: ordered.iter().map(|c| c.msg_id).collect(),
        saved_at: epoch_timestamp(ordered),
        e2ee: manifest.and_then(|c| c.e2ee.clone()),
        extra: manifest.map(|c| c.extra.clone()).unwrap_or_default(),
    }
}

/// Разбирает уже прочитанные части, догружая недостающие по ID из манифеста.
async fn evaluate(client: &Client, peer: PeerRef, scan: &mut Scan) -> Option<Snapshot> {
    let (manifests, legacy) = candidates(&scan.parsed);
    if let Some(legacy) = &legacy {
        let wins = manifests.first().is_none_or(|manifest| {
            let legacy_key = (
                legacy.saved_at,
                legacy.ids.iter().copied().max().unwrap_or(0),
            );
            legacy_key > (manifest.saved_at, manifest.max_id)
        });
        if wins {
            return Some(legacy.clone());
        }
    }

    let mut partial_manifest_at: i64 = i64::MIN;
    for candidate in manifests.iter().take(MAX_MANIFEST_ATTEMPTS) {
        let missing = candidate.ids.iter().any(|id| !scan.seen.contains(id));
        if missing {
            let rounds = scan
                .manifest_rounds
                .entry(candidate.chunk0.msg_id)
                .or_insert(0);
            if *rounds < 2 {
                *rounds += 1;
                fetch_chunks(client, peer, scan, &candidate.ids).await;
            }
        }
        let total = candidate.chunk0.total_chunks;
        let mut ordered = vec![candidate.chunk0.clone()];
        let mut ok = candidate.ids.len() as i64 + 1 == total;
        if ok {
            for (index, id) in candidate.ids.iter().enumerate() {
                let Some(chunk) = scan.parsed.get(id) else {
                    ok = false;
                    break;
                };
                if chunk.chunk_index != index as i64 + 1 || chunk.total_chunks != total {
                    ok = false;
                    break;
                }
                ordered.push(chunk.clone());
            }
        }
        if !ok {
            partial_manifest_at = partial_manifest_at.max(candidate.saved_at);
            continue;
        }
        let effective = epoch_timestamp(&ordered);
        if let Some(legacy) = &legacy {
            if legacy.saved_at > effective {
                return Some(legacy.clone());
            }
        }
        return Some(snapshot_from_ordered(&ordered));
    }
    if let Some(legacy) = &legacy {
        if legacy.saved_at > partial_manifest_at {
            return Some(legacy.clone());
        }
    }
    None
}

/// Находит актуальный индекс канала. `None` — индекса TeleDrive ещё нет.
/// Ошибка означает, что индекс есть, но прочитать его целиком не удалось:
/// в этом случае перезаписывать его нельзя, чтобы не потерять чужие записи.
pub async fn discover(client: &Client, peer: PeerRef) -> Result<Option<Snapshot>> {
    let mut scan = Scan::default();
    // Закреплённый манифест и последние сообщения читаются параллельно, как в TeleDrive.
    let (pinned, recent) = tokio::join!(fetch_pinned(client, peer), fetch_recent(client, peer));
    match pinned {
        Ok(messages) => {
            scan.fetch_succeeded = true;
            scan.pinned_len = messages.len();
            for msg in &messages {
                add_message(&mut scan, msg);
            }
        }
        Err(err) => {
            scan.fetch_failed = true;
            tracing::warn!("Telegram: не удалось прочитать закреплённые сообщения индекса TeleDrive: {err:#}");
        }
    }
    match recent {
        Ok(messages) => {
            scan.fetch_succeeded = true;
            scan.recent_len = messages.len();
            scan.recent_min_id = messages
                .iter()
                .map(Message::id)
                .filter(|id| *id > 0)
                .min();
            for msg in &messages {
                add_message(&mut scan, msg);
            }
        }
        Err(err) => {
            scan.fetch_failed = true;
            tracing::warn!("Telegram: не удалось прочитать последние сообщения индекса TeleDrive: {err:#}");
        }
    }

    if let Some(snapshot) = evaluate(client, peer, &mut scan).await {
        return Ok(Some(snapshot));
    }
    if let Some(snapshot) = scan_search(client, peer, &mut scan).await {
        return Ok(Some(snapshot));
    }
    if let Some(snapshot) = scan_history(client, peer, &mut scan).await {
        return Ok(Some(snapshot));
    }
    if let Some(snapshot) = evaluate(client, peer, &mut scan).await {
        return Ok(Some(snapshot));
    }

    if scan.parsed.values().any(is_manifest) {
        bail!("Telegram: индекс TeleDrive прочитан не полностью (нет части манифеста)");
    }
    if !scan.fetch_succeeded {
        bail!("Telegram: не удалось прочитать индекс TeleDrive (сеть)");
    }
    let channel_is_empty =
        !scan.fetch_failed && scan.recent_len == 0 && scan.pinned_len == 0 && !scan.saw_marker;
    if channel_is_empty {
        return Ok(None);
    }
    if !scan.saw_marker
        && !scan.fetch_failed
        && !scan.scan_failed
        && !scan.timed_out
        && !scan.history_truncated
    {
        return Ok(None);
    }
    if scan.timed_out || scan.history_truncated {
        bail!("Telegram: не удалось прочитать индекс TeleDrive (превышено время)");
    }
    bail!("Telegram: индекс TeleDrive не найден")
}

async fn delete_ids(client: &Client, peer: PeerRef, ids: &[i32]) {
    for batch in ids.chunks(100) {
        if batch.is_empty() {
            continue;
        }
        if let Err(err) = client.delete_messages(peer, batch).await {
            tracing::warn!("Telegram: не удалось удалить старую часть индекса TeleDrive: {err}");
        }
    }
}

/// Отправляет новую версию индекса. `mutate` получает актуальный список
/// записей и возвращает `true`, если его нужно записать.
pub async fn publish<F>(client: &Client, peer: PeerRef, mut mutate: F) -> Result<bool>
where
    F: FnMut(&mut Vec<Value>) -> Result<bool>,
{
    for attempt in 0..3 {
        let current = discover(client, peer).await?;
        let mut files = current
            .as_ref()
            .map(|snapshot| snapshot.files.clone())
            .unwrap_or_default();
        if !mutate(&mut files)? {
            return Ok(false);
        }
        let now = chrono::Utc::now().timestamp_millis();
        let saved_at = current
            .as_ref()
            .map(|snapshot| now.max(snapshot.saved_at + 1))
            .unwrap_or(now);
        let parts = pack_files(&files)?;
        let total_chunks = parts.len() as i64 + 1;
        // Сначала готовим все тексты частей: иначе ошибка упаковки после
        // отправки оставила бы в канале осиротевшие сообщения.
        let mut texts = Vec::with_capacity(parts.len());
        for (index, part) in parts.iter().enumerate() {
            let chunk = OutChunk {
                teledrive_index: true,
                version: VERSION,
                chunk_index: index as i64 + 1,
                total_chunks,
                saved_at: Some(saved_at),
                chunk_msg_ids: None,
                e2ee: None,
                files: part,
                extra: Map::new(),
            };
            texts.push(checked_text(&chunk)?);
        }
        let mut sent_ids: Vec<i32> = Vec::with_capacity(parts.len());
        let mut send_failed = false;
        for text in texts {
            match client
                .send_message(peer, InputMessage::new().text(text))
                .await
            {
                Ok(msg) => sent_ids.push(msg.id()),
                Err(err) => {
                    tracing::warn!("Telegram: отправка части индекса TeleDrive не удалась: {err}");
                    send_failed = true;
                    break;
                }
            }
        }
        if send_failed {
            delete_ids(client, peer, &sent_ids).await;
            continue;
        }
        // Перед публикацией манифеста убеждаемся, что другой клиент не изменил
        // индекс, пока мы отправляли части: иначе его записи были бы потеряны.
        let unchanged = match discover(client, peer).await {
            Ok(before) => match (&current, &before) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.ids == b.ids && a.saved_at == b.saved_at && a.files == b.files
                }
                _ => false,
            },
            Err(err) => {
                tracing::warn!("Telegram: повторное чтение индекса TeleDrive не удалось: {err:#}");
                false
            }
        };
        if !unchanged {
            delete_ids(client, peer, &sent_ids).await;
            tracing::warn!(
                "Telegram: индекс TeleDrive изменён во время записи, повтор (попытка {})",
                attempt + 1
            );
            continue;
        }
        let manifest = OutChunk {
            teledrive_index: true,
            version: VERSION,
            chunk_index: 0,
            total_chunks,
            saved_at: Some(saved_at),
            chunk_msg_ids: Some(&sent_ids),
            e2ee: current.as_ref().and_then(|snapshot| snapshot.e2ee.as_ref()),
            files: &[],
            extra: current
                .as_ref()
                .map(|snapshot| snapshot.extra.clone())
                .unwrap_or_default(),
        };
        let text = match checked_text(&manifest) {
            Ok(text) => text,
            Err(err) => {
                delete_ids(client, peer, &sent_ids).await;
                return Err(err);
            }
        };
        let manifest_id = match client
            .send_message(peer, InputMessage::new().text(text))
            .await
        {
            Ok(msg) => msg.id(),
            Err(err) => {
                tracing::warn!("Telegram: отправка манифеста индекса TeleDrive не удалась: {err}");
                delete_ids(client, peer, &sent_ids).await;
                continue;
            }
        };
        if let Err(err) = client.pin_message(peer, manifest_id).await {
            tracing::warn!("Telegram: не удалось закрепить манифест индекса TeleDrive: {err}");
        }
        match discover(client, peer).await {
            Ok(Some(snapshot)) if snapshot.ids.first() == Some(&manifest_id) => {
                if let Some(previous) = &current {
                    let old: Vec<i32> = previous
                        .ids
                        .iter()
                        .copied()
                        .filter(|id| *id != manifest_id && !sent_ids.contains(id))
                        .collect();
                    delete_ids(client, peer, &old).await;
                }
                return Ok(true);
            }
            Ok(_) => {
                tracing::warn!(
                    "Telegram: индекс TeleDrive изменён во время записи, повтор (попытка {})",
                    attempt + 1
                );
            }
            Err(err) => {
                tracing::warn!("Telegram: не удалось проверить индекс TeleDrive: {err:#}");
            }
        }
        // Если наш манифест не стал живым (или проверка не удалась), убираем
        // только что отправленный набор; старый манифест и его части не тронуты.
        let mut ours = sent_ids;
        ours.push(manifest_id);
        delete_ids(client, peer, &ours).await;
    }
    bail!("Telegram: не удалось закрепить индекс TeleDrive — канал изменяется другой программой")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn file(i: i32) -> Value {
        json!({
            "id": format!("file_{i}"),
            "name": format!("report-{i}.pdf"),
            "size": 1024 + i,
            "mime": "application/pdf",
            "folderPath": "/Documents/Work/",
            "messageId": 1000 + i,
            "channelId": "-100123",
            "uploadedAt": 1700000000000i64 + i as i64,
            "hash": "a".repeat(64),
            "starred": false,
            "trashed": false,
            "archived": false,
            "customField": { "keep": true }
        })
    }

    fn chunk(msg_id: i32, index: i64, total: i64, saved: Option<i64>) -> Parsed {
        parse_chunk(
            &json!({
                "teledrive_index": true,
                "version": 2,
                "chunkIndex": index,
                "totalChunks": total,
                "savedAt": saved,
                "files": [file(msg_id)]
            })
            .to_string(),
            msg_id,
            msg_id as i64 * 10,
        )
        .unwrap()
    }

    #[test]
    fn parses_plain_and_gzip_chunks_like_teledrive() {
        let payload = json!({
            "teledrive_index": true,
            "version": 3,
            "chunkIndex": 0,
            "totalChunks": 1,
            "savedAt": 1700000000123i64,
            "chunkMsgIds": [],
            "e2ee": {
                "v": 2,
                "vaultId": "vault",
                "saltB64": "c2FsdA==",
                "canaryIvB64": "aXY=",
                "canaryCtB64": "Y3Q=",
                "mode": "auto",
                "accountKeyB64": "a2V5",
                "updatedAt": 123,
                "encryptNewUploads": true,
                "unknown": "drop"
            },
            "files": [file(1), json!({"id": "", "name": "bad"}), json!({"id": "nopath"})],
            "future": 7
        });
        let plain = serde_json::to_string(&payload).unwrap();
        let parsed = parse_chunk(&plain, 501, 1700000000000).unwrap();
        assert_eq!(parsed.chunk_index, 0);
        assert_eq!(parsed.total_chunks, 1);
        assert_eq!(parsed.saved_at, Some(1700000000123));
        assert_eq!(parsed.files.len(), 2);
        assert_eq!(parsed.files[0]["folderPath"], "/Documents/Work");
        assert_eq!(parsed.files[0]["customField"]["keep"], true);
        assert_eq!(parsed.files[1]["folderPath"], "/");
        let e2ee = parsed.e2ee.as_ref().unwrap();
        assert_eq!(e2ee["v"], 2);
        assert_eq!(e2ee["mode"], "auto");
        assert_eq!(e2ee["updatedAt"], 123);
        assert_eq!(e2ee["encryptNewUploads"], true);
        assert!(e2ee.get("unknown").is_none());
        assert!(parsed.extra.contains_key("future"));
        assert!(is_manifest(&parsed));

        let text = serialize_out(&OutChunk {
            teledrive_index: true,
            version: 3,
            chunk_index: 1,
            total_chunks: 2,
            saved_at: Some(42),
            chunk_msg_ids: None,
            e2ee: None,
            files: &[file(2)],
            extra: Map::new(),
        })
        .unwrap();
        assert!(text.starts_with("teledrive_index gz:"));
        let parsed = parse_chunk(&text, 502, 0).unwrap();
        assert_eq!(parsed.chunk_index, 1);
        assert_eq!(parsed.total_chunks, 2);
        assert_eq!(parsed.saved_at, Some(42));
        assert_eq!(parsed.files[0]["id"], "file_2");
    }

    #[test]
    fn rejects_malformed_chunks() {
        assert!(parse_chunk("not json", 1, 0).is_none());
        assert!(parse_chunk(r#"{"teledrive_index":true}"#, 1, 0).is_none());
        assert!(parse_chunk(&json!({"teledrive_index": true, "chunkIndex": 2, "totalChunks": 2, "files": []}).to_string(), 1, 0).is_none());
        assert!(parse_chunk(&json!({"teledrive_index": true, "chunkIndex": 0, "totalChunks": 0, "files": []}).to_string(), 1, 0).is_none());
        assert!(parse_chunk(&json!({"teledrive_index": false, "chunkIndex": 0, "totalChunks": 1, "files": []}).to_string(), 1, 0).is_none());
        assert!(parse_chunk(&json!({"teledrive_index": true, "chunkIndex": 0, "totalChunks": 1}).to_string(), 1, 0).is_none());
    }

    #[test]
    fn manifest_requires_exact_unique_ids() {
        let parsed = |ids: Value, total: i64| {
            parse_chunk(
                &json!({
                    "teledrive_index": true,
                    "chunkIndex": 0,
                    "totalChunks": total,
                    "savedAt": 10,
                    "chunkMsgIds": ids,
                    "files": []
                })
                .to_string(),
                10,
                0,
            )
            .unwrap()
        };
        assert!(is_manifest(&parsed(json!([]), 1)));
        assert!(is_manifest(&parsed(json!([2, 3]), 3)));
        assert!(!is_manifest(&parsed(json!([2]), 3)));
        assert!(!is_manifest(&parsed(json!([2, 2]), 3)));
        assert!(!is_manifest(&parsed(json!([2, 3, 4]), 3)));
        let mut no_saved = parsed(json!([]), 1);
        no_saved.saved_at = None;
        assert!(!is_manifest(&no_saved));
        // Невалидный массив ID не превращается в манифест.
        let invalid = parse_chunk(
            &json!({
                "teledrive_index": true,
                "chunkIndex": 0,
                "totalChunks": 2,
                "savedAt": 10,
                "chunkMsgIds": [2, "x"],
                "files": []
            })
            .to_string(),
            10,
            0,
        )
        .unwrap();
        assert!(invalid.chunk_msg_ids.is_none());
        assert!(!is_manifest(&invalid));
        let negative = parse_chunk(
            &json!({
                "teledrive_index": true,
                "chunkIndex": 0,
                "totalChunks": 2,
                "savedAt": 10,
                "chunkMsgIds": [2, -1],
                "files": []
            })
            .to_string(),
            10,
            0,
        )
        .unwrap();
        assert!(negative.chunk_msg_ids.is_none());
        assert!(!is_manifest(&negative));
    }

    #[test]
    fn packs_chunks_within_limits_and_roundtrips() {
        let files: Vec<Value> = (0..125).map(file).collect();
        let parts = pack_files(&files).unwrap();
        assert!(parts.len() >= 3);
        assert!(parts.iter().all(|part| part.len() <= FILE_CAP));
        let ids: Vec<i32> = (2..=parts.len() as i32 + 1).collect();
        let manifest = OutChunk {
            teledrive_index: true,
            version: VERSION,
            chunk_index: 0,
            total_chunks: parts.len() as i64 + 1,
            saved_at: Some(1),
            chunk_msg_ids: Some(&ids),
            e2ee: None,
            files: &[],
            extra: Map::new(),
        };
        let text = checked_text(&manifest).unwrap();
        assert!(text.len() <= TEXT_LIMIT);
        let parsed = parse_chunk(&text, 1, 0).unwrap();
        assert!(is_manifest(&parsed));
        let mut ordered = vec![parsed];
        for (index, part) in parts.into_iter().enumerate() {
            let chunk = OutChunk {
                teledrive_index: true,
                version: VERSION,
                chunk_index: index as i64 + 1,
                total_chunks: (index + 2) as i64,
                saved_at: Some(1),
                chunk_msg_ids: None,
                e2ee: None,
                files: &part,
                extra: Map::new(),
            };
            let text = checked_text(&chunk).unwrap();
            assert!(text.len() <= TEXT_LIMIT);
            ordered.push(parse_chunk(&text, index as i32 + 2, 0).unwrap());
        }
        let normalized: Vec<Value> = files
            .iter()
            .map(|f| {
                let mut f = f.clone();
                f["folderPath"] = json!("/Documents/Work");
                f
            })
            .collect();
        assert_eq!(merge_files(&ordered), normalized);
        assert!(pack_files(&[]).unwrap().is_empty());
    }

    #[test]
    fn oversized_manifest_and_entry_are_rejected() {
        let ids: Vec<i32> = (1..=2000).collect();
        let manifest = OutChunk {
            teledrive_index: true,
            version: VERSION,
            chunk_index: 0,
            total_chunks: ids.len() as i64 + 1,
            saved_at: Some(1),
            chunk_msg_ids: Some(&ids),
            e2ee: None,
            files: &[],
            extra: Map::new(),
        };
        assert!(checked_text(&manifest).is_err());
        // Длинная несжимаемая строка: gzip не должен пропустить запись в лимит.
        use sha2::{Digest, Sha256};
        let mut huge_name = String::new();
        let mut counter = 0u64;
        while huge_name.len() < 8000 {
            let digest = Sha256::digest(counter.to_le_bytes());
            for byte in digest {
                huge_name.push_str(&format!("{byte:02x}"));
            }
            counter += 1;
        }
        let huge = json!({"id": "big", "name": huge_name});
        assert!(pack_files(&[huge]).is_err());
    }

    #[test]
    fn e2ee_is_normalized_and_validated_like_teledrive() {
        let parse = |e2ee: Value, index: i64| {
            parse_chunk(
                &json!({
                    "teledrive_index": true,
                    "chunkIndex": index,
                    "totalChunks": if index == 0 { 1 } else { 2 },
                    "savedAt": 10,
                    "files": [],
                    "e2ee": e2ee
                })
                .to_string(),
                1,
                0,
            )
            .unwrap()
        };
        let base = json!({
            "vaultId": "vault",
            "saltB64": "salt",
            "canaryIvB64": "iv",
            "canaryCtB64": "ct"
        });
        let with = |mut value: Value, extra: Value| {
            for (k, v) in extra.as_object().unwrap() {
                value[k] = v.clone();
            }
            value
        };
        let v1 = parse(
            with(
                base.clone(),
                json!({
                    "v": 1,
                    "mode": "unexpected",
                    "updatedAt": -5,
                    "accountKeyB64": "key",
                    "encryptNewUploads": "yes",
                    "extra": 1
                }),
            ),
            0,
        );
        let e2ee = v1.e2ee.unwrap();
        assert_eq!(e2ee["v"], 1);
        assert_eq!(e2ee["mode"], "passphrase");
        assert_eq!(e2ee["updatedAt"], 0);
        assert!(e2ee.get("accountKeyB64").is_none());
        assert!(e2ee.get("encryptNewUploads").is_none());
        assert!(e2ee.get("extra").is_none());
        assert_eq!(e2ee.as_object().unwrap().len(), 7);

        let auto = parse(
            with(
                base.clone(),
                json!({
                    "v": 2,
                    "mode": "auto",
                    "accountKeyB64": "key",
                    "updatedAt": 42,
                    "encryptNewUploads": true
                }),
            ),
            0,
        )
        .e2ee
        .unwrap();
        assert_eq!(auto["accountKeyB64"], "key");
        assert_eq!(auto["updatedAt"], 42);
        assert_eq!(auto["encryptNewUploads"], true);

        assert!(parse(with(base.clone(), json!({"v": 2})), 0).e2ee.is_none());
        assert!(parse(
            with(base.clone(), json!({"v": 2, "mode": "auto"})),
            0
        )
        .e2ee
        .is_none());
        assert!(parse(
            with(base.clone(), json!({"v": 2, "mode": "auto", "accountKeyB64": ""})),
            0
        )
        .e2ee
        .is_none());
        assert!(parse(with(base.clone(), json!({"v": 3})), 0).e2ee.is_none());
        assert!(parse(json!({"v": 2}), 0).e2ee.is_none());
        assert!(parse(
            with(base.clone(), json!({"v": 2, "mode": "passphrase"})),
            1
        )
        .e2ee
        .is_none());
        let passphrase = parse(
            with(
                base.clone(),
                json!({
                    "v": 2,
                    "mode": "passphrase",
                    "accountKeyB64": "ignored",
                    "updatedAt": 0
                }),
            ),
            0,
        )
        .e2ee
        .unwrap();
        assert!(passphrase.get("accountKeyB64").is_none());
        assert_eq!(passphrase["mode"], "passphrase");
    }

    #[test]
    fn merge_files_keeps_first_position_and_last_value() {
        let parse = |msg_id: i32, files: Value| {
            parse_chunk(
                &json!({
                    "teledrive_index": true,
                    "chunkIndex": 1,
                    "totalChunks": 3,
                    "files": files
                })
                .to_string(),
                msg_id,
                0,
            )
            .unwrap()
        };
        let first = parse(
            1,
            json!([
                {"id": "a", "name": "a-1"},
                {"id": "b", "name": "b-1"}
            ]),
        );
        let second = parse(
            2,
            json!([
                {"id": "b", "name": "b-2"},
                {"id": "c", "name": "c-1"},
                {"id": "a", "name": "a-2"}
            ]),
        );
        let merged = merge_files(&[first, second]);
        let ids: Vec<&str> = merged.iter().map(|f| f["id"].as_str().unwrap()).collect();
        let names: Vec<&str> = merged.iter().map(|f| f["name"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "b", "c"]);
        assert_eq!(names, ["a-2", "b-2", "c-1"]);
    }

    #[test]
    fn keeps_unknown_fields_when_rebuilding_manifest() {
        let parsed = parse_chunk(
            &json!({
                "teledrive_index": true,
                "version": 2,
                "chunkIndex": 0,
                "totalChunks": 1,
                "savedAt": 10,
                "chunkMsgIds": [],
                "files": [],
                "brandNewField": "keep me"
            })
            .to_string(),
            5,
            0,
        )
        .unwrap();
        assert_eq!(parsed.extra["brandNewField"], "keep me");
        assert_eq!(parsed.version, 2);
    }

    #[test]
    fn normalizes_paths_and_maps_storage_folders() {
        assert_eq!(normalize_folder(""), "/");
        assert_eq!(normalize_folder(" / "), "/");
        assert_eq!(normalize_folder("/Documents/Work/"), "/Documents/Work");
        assert_eq!(normalize_folder("//A/ B //"), "/A/B");
        assert_eq!(mapped_folder(""), "/SteadyBackup");
        assert_eq!(mapped_folder("backups/2026"), "/SteadyBackup/backups/2026");
    }

    #[test]
    fn legacy_snapshot_requires_contiguous_chunks_and_picks_newest_epoch() {
        let mut parsed = HashMap::new();
        parsed.insert(10, chunk(10, 0, 2, Some(100)));
        parsed.insert(11, chunk(11, 1, 2, Some(100)));
        parsed.insert(20, chunk(20, 0, 2, Some(200)));
        parsed.insert(21, chunk(21, 1, 2, Some(200)));
        // Более новая, но неполная запись не должна выбираться.
        parsed.insert(30, chunk(30, 0, 2, Some(300)));
        let snapshot = legacy_snapshot(&parsed).unwrap();
        assert_eq!(snapshot.saved_at, 200);
        assert_eq!(snapshot.ids, vec![20, 21]);
        assert_eq!(snapshot.files.len(), 2);
    }

    #[test]
    fn split_epochs_handles_manifest_last_like_teledrive() {
        let chunks = vec![
            chunk(10, 0, 2, Some(50)),
            chunk(11, 1, 2, Some(50)),
            chunk(20, 0, 2, Some(60)),
            chunk(21, 1, 2, Some(60)),
        ];
        let epochs = split_epochs(chunks);
        assert_eq!(epochs.len(), 2);
        assert_eq!(
            epochs[0].iter().map(|c| c.msg_id).collect::<Vec<_>>(),
            vec![10, 11]
        );
        assert!(coherent_epoch(&epochs[0]).is_some());
        assert_eq!(
            epochs[1].iter().map(|c| c.msg_id).collect::<Vec<_>>(),
            vec![20, 21]
        );

        // COW-запись: манифест (chunkIndex=0) отправлен последним с тем же savedAt.
        let mut commit = chunk(12, 0, 2, Some(70));
        commit.chunk_msg_ids = Some(vec![11]);
        let chunks = vec![chunk(11, 1, 2, Some(70)), commit];
        assert!(is_manifest(&chunks[1]));
        let epochs = split_epochs(chunks);
        assert_eq!(epochs.len(), 1);
        let ordered = coherent_epoch(&epochs[0]).unwrap();
        assert_eq!(
            ordered.iter().map(|c| c.chunk_index).collect::<Vec<_>>(),
            vec![0, 1]
        );
        assert_eq!(
            ordered.iter().map(|c| c.msg_id).collect::<Vec<_>>(),
            vec![12, 11]
        );
    }
}
