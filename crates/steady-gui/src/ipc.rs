use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::ClientOptions;

static SESSION: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

pub fn set_session(value: Option<String>) {
    *SESSION.lock().unwrap_or_else(|e| e.into_inner()) = value;
}

pub fn logout() {
    let old = SESSION.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(id) = old {
        std::thread::spawn(move || {
            let _ = call(json!({"cmd":"auth_logout","session":id}));
        });
    }
}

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

// До передачи пароля или идентификатора сессии проверяем процесс на другом
// конце штатного канала. Имя канала само по себе не подтверждает личность службы.
fn verify_server(stream: &tokio::net::windows::named_pipe::NamedPipeClient) -> Result<()> {
    use std::{os::windows::io::AsRawHandle, ptr::null};
    use windows_sys::Win32::System::{Pipes::GetNamedPipeServerProcessId, Services::*};
    let mut pid = 0;
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0;
    // Дескриптор канала заимствован. Оба дескриптора SCM закрываем здесь.
    unsafe {
        ensure!(
            GetNamedPipeServerProcessId(stream.as_raw_handle(), &mut pid) != 0 && pid != 0,
            "Не удалось проверить процесс службы"
        );
        let scm = OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT);
        ensure!(!scm.is_null(), "Нет доступа к диспетчеру служб");
        let service = OpenServiceW(scm, windows_sys::w!("SteadyBackup"), SERVICE_QUERY_STATUS);
        CloseServiceHandle(scm);
        ensure!(!service.is_null(), "Служба SteadyBackup недоступна");
        let ok = QueryServiceStatusEx(
            service,
            SC_STATUS_PROCESS_INFO,
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast(),
            std::mem::size_of_val(&status) as u32,
            &mut needed,
        );
        CloseServiceHandle(service);
        ensure!(
            ok != 0 && status.dwProcessId == pid,
            "Канал не принадлежит службе SteadyBackup"
        );
    }
    Ok(())
}

// Каждый запрос живёт в отдельном соединении. При обрыве нельзя повторять
// изменяющие команды: служба уже могла их выполнить.
async fn request(mut query: Value) -> Result<Value> {
    query["req_id"] = json!(1);
    let mut line = serde_json::to_vec(&query)?;
    line.push(b'\n');
    ensure!(line.len() <= 8 * 1024 * 1024, "Запрос превышает 8 МиБ");
    let path = pipe();
    let mut stream = ClientOptions::new()
        .open(&path)
        .context("Нет связи со службой SteadyBackup")?;
    if path.eq_ignore_ascii_case(r"\\.\pipe\SteadyBackup") {
        verify_server(&stream)?;
    }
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

pub fn call(mut query: Value) -> Result<Value> {
    if query["session"].is_null() {
        if let Some(id) = SESSION.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            query["session"] = json!(id);
        }
    }
    let timeout = match query["cmd"].as_str() {
        Some("telegram_download") => 24 * 3600,
        Some("telegram_list" | "telegram_finish" | "telegram_qr_poll" | "telegram_compat" | "test_storage") => 280,
        Some("gdrive_auth_finish") => 320,
        Some("list_its_configurations") => 140,
        Some("auth_status" | "status" | "list_jobs" | "history") => 10,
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
