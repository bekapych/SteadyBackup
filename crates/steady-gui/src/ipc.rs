use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ClientOptions;

pub fn pipe() -> String {
    let name = std::env::var("STEADY_PIPE")
        .ok()
        .filter(|s| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        })
        .unwrap_or_else(|| "SteadyBackup".into());
    format!(r"\\.\pipe\{name}")
}

// Каждый запрос живёт в отдельном соединении. При обрыве нельзя повторять
// изменяющие команды: служба уже могла их выполнить.
async fn request(mut query: Value) -> Result<Value> {
    query["req_id"] = json!(1);
    let mut line = serde_json::to_vec(&query)?;
    line.push(b'\n');
    ensure!(line.len() <= 8 * 1024 * 1024, "Запрос превышает 8 МиБ");
    let mut stream = ClientOptions::new()
        .open(pipe())
        .context("Нет связи со службой SteadyBackup")?;
    stream.write_all(&line).await?;
    let mut reply = Vec::new();
    BufReader::new(stream)
        .take(64 * 1024 * 1024)
        .read_until(b'\n', &mut reply)
        .await?;
    ensure!(reply.last() == Some(&b'\n'), "Неполный ответ службы");
    let mut data: Value = serde_json::from_slice(&reply)?;
    if data["ok"] != true {
        bail!("{}", data["error"].as_str().unwrap_or("Ошибка службы"))
    }
    ensure!(data["id"] == 1, "Неверный номер ответа");
    Ok(data["result"].take())
}

pub fn call(query: Value) -> Result<Value> {
    let timeout = match query["cmd"].as_str() {
        Some("gdrive_auth_finish") => 320,
        Some("list_its_configurations") => 140,
        Some("status" | "list_jobs" | "history") => 10,
        _ => 100,
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::time::timeout(Duration::from_secs(timeout), request(query))
                .await
                .context("Истекло время ожидания ответа службы")?
        })
}
