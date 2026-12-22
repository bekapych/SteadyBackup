use super::*;
use anyhow::{ensure, Context as _, Result};
use gpui_component::{
    button::Button,
    checkbox::Checkbox,
    menu::{DropdownMenu, PopupMenuItem},
    Disableable,
};
use std::collections::HashMap;
use views::{button, panel};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Source,
    Destination,
    Archive,
    Schedule,
}

impl Step {
    fn title(self) -> &'static str {
        match self {
            Self::Source => "Источник",
            Self::Destination => "Куда сохранять",
            Self::Archive => "Архив и хранение",
            Self::Schedule => "Запуск",
        }
    }
}

fn job_steps(job: &Value) -> &'static [Step] {
    use Step::*;
    match text(&job["source"]["type"]) {
        "one_c_update" | "one_c_download" => &[Source, Schedule],
        _ => &[Source, Destination, Archive, Schedule],
    }
}

fn field_step(key: &str) -> Step {
    match key {
        "name" | "source" => Step::Source,
        "destinations" => Step::Destination,
        "archive" | "retention" => Step::Archive,
        _ => Step::Schedule,
    }
}

fn toggle_choice(values: &mut Value, choice: &str) {
    if let Some(items) = values.as_array_mut() {
        if items.iter().any(|v| v == choice) {
            items.retain(|v| v != choice);
        } else {
            items.push(json!(choice));
        }
    }
}

fn job_issue(job: &Value) -> Option<(Step, &'static str)> {
    let src = &job["source"];
    if text(&job["name"]).trim().is_empty() {
        return Some((Step::Source, "Введите название задания"));
    }
    if src["type"] == "files" && list(&src["paths"]).is_empty() {
        return Some((Step::Source, "Укажите файлы или папки для копирования"));
    }
    if src["type"] == "ms_sql" {
        if text(&src["connection"]).is_empty() && text(&src["server"]).trim().is_empty() {
            return Some((Step::Source, "Укажите SQL Server или выберите подключение"));
        }
        if text(&src["backup_dir"]).trim().is_empty() {
            return Some((Step::Source, "Укажите временную папку для копий SQL Server"));
        }
    }
    if job_steps(job).contains(&Step::Destination) {
        let targets = list(&job["destinations"]);
        if targets.is_empty() {
            return Some((Step::Destination, "Добавьте назначение"));
        }
        for target in targets {
            match text(&target["type"]) {
                "local" | "smb" if text(&target["path"]).trim().is_empty() => {
                    return Some((Step::Destination, "Укажите папку назначения"))
                }
                "storage" if text(&target["storage"]).is_empty() => {
                    return Some((Step::Destination, "Выберите хранилище"))
                }
                _ => {}
            }
        }
    }
    if job["schedule"]["type"] == "weekly" && list(&job["schedule"]["days"]).is_empty() {
        return Some((Step::Schedule, "Выберите хотя бы один день недели"));
    }
    None
}

pub struct Editor {
    pub advanced: bool,
    pub step: Step,
    pub databases: Vec<String>,
    pub qr: Option<Value>,
    pub form: Form,
    pub draft: Value,
    pub fields: HashMap<String, Entity<InputState>>,
}
impl Editor {
    pub fn cancel_login(&mut self) {
        if self.draft["target"]["type"] == "telegram" && self.draft["target"]["flow"].is_string() {
            let flow = self.draft["target"]["flow"].take();
            self.qr = None;
            std::thread::spawn(move || {
                let _ = ipc::call(json!({"cmd":"telegram_cancel","flow":flow}));
            });
        }
    }
}
fn qr_panel(rows: &Value, cx: &Context<Client>) -> Div {
    let rows = list(rows).to_owned();
    let cell = px((260.0 / (rows.len() + 8) as f32).floor());
    let side = cell * (rows.len() + 8) as f32;
    let code = canvas(
        |_, _, _| (),
        move |bounds, _, window, _| {
            window.paint_quad(gpui::fill(bounds, white()));
            for (y, row) in rows.iter().enumerate() {
                for (x, b) in text(row).bytes().enumerate() {
                    if b == b'1' {
                        let origin =
                            bounds.origin + point(cell * (x + 4) as f32, cell * (y + 4) as f32);
                        window
                            .paint_quad(gpui::fill(Bounds::new(origin, size(cell, cell)), black()));
                    }
                }
            }
        },
    )
    .size(side)
    .flex_shrink_0();
    v_flex().flex_1().min_h_0().child(div().id("qr-scroll").flex_1().min_h_0().overflow_y_scroll().child(
        panel(cx).items_center().gap_3()
        .child("Вход в Telegram по QR-коду")
        .child("На телефоне откройте Telegram → Настройки → Устройства → Подключить устройство.")
        .child(code)
        .child("Отсканируйте код и подтвердите вход. Код обновляется автоматически.")
        .child(button(cx,"qr-cancel","Отменить вход",false,|s,_,_|{
            if let Some(e)=&mut s.editor{
                e.cancel_login();
            }
            s.notice.clear();
        }))
    ))
}
fn secret(k: &str) -> bool {
    k.ends_with("password")
        || matches!(
            k,
            "key_passphrase"
                | "unlock_code"
                | "bot_token"
                | "client_secret"
                | "refresh_token"
                | "api_hash"
                | "login_code"
        )
}
fn optional_number(k: &str) -> bool {
    matches!(k, "timeout_minutes" | "port" | "db_port")
}
fn parse(old: &Value, k: &str, s: &str) -> Result<Value> {
    if s.is_empty() && old.is_null() {
        return Ok(Value::Null);
    }
    if secret(k) && s.is_empty() {
        return Ok(old.clone());
    }
    if s.is_empty()
        && matches!(
            k,
            "timeout_minutes"
                | "work_dir"
                | "connection"
                | "group"
                | "key_file"
                | "key_passphrase"
                | "volume_size"
                | "platform_exe"
                | "since"
                | "host_key"
                | "pg_dump"
                | "db_port"
                | "names_from"
                | "path_template"
                | "client_id"
                | "account"
        )
    {
        return Ok(Value::Null);
    }
    if old.is_number() || optional_number(k) {
        return Ok(json!(s
            .trim()
            .parse::<u32>()
            .with_context(|| format!("{}: требуется число", label(k)))?));
    }
    if old.is_array() {
        let items = s.lines().map(str::trim).filter(|s| !s.is_empty());
        if k == "days" && old[0].is_number() {
            let mut days = vec![];
            for d in items {
                let n = d.parse::<u32>().context("Номер дня: 1–31")?;
                ensure!((1..=31).contains(&n), "Номер дня: 1–31");
                days.push(n)
            }
            return Ok(json!(days));
        }
        return Ok(json!(items
            .map(|x| if k == "times" && x.len() == 5 {
                format!("{x}:00")
            } else {
                x.to_owned()
            })
            .collect::<Vec<_>>()));
    }
    Ok(json!(s))
}
#[derive(PartialEq)]
pub(super) struct SftpProbe {
    host: String,
    port: u64,
}

impl SftpProbe {
    pub(super) fn new(target: &Value) -> Option<Self> {
        if target["type"] != "sftp" || !text(&target["host_key"]).is_empty() {
            return None;
        }
        Some(Self {
            host: target["host"].as_str()?.to_owned(),
            port: target["port"].as_u64()?,
        })
    }

    fn apply(&self, target: &mut Value, key: &str) -> bool {
        let Some(hash) = key.strip_prefix("SHA256:") else {
            return false;
        };
        if hash.len() != 43
            || !hash.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
            || Self::new(target).as_ref() != Some(self)
        {
            return false;
        }
        target["host_key"] = json!(key);
        true
    }
}

impl Editor {
    pub(super) fn fill_sftp_key(&mut self, probe: &SftpProbe, key: &str, cx: &App) -> bool {
        // Пока служба подключалась, пользователь мог изменить сервер, порт или отпечаток.
        if self.form != Form::Storage || self.capture(cx).is_err()
            || !probe.apply(&mut self.draft["target"], key)
        {
            return false;
        }
        self.fields.remove("/target/host_key");
        true
    }

    fn capture(&mut self, cx: &App) -> Result<()> {
        let mut v = self.draft.clone();
        for (path, field) in &self.fields {
            let old = v.pointer_mut(path).context("Поле недоступно")?;
            *old = parse(
                old,
                path.rsplit('/').next().unwrap_or_default(),
                &field.read(cx).value(),
            )?;
        }
        self.draft = v;
        Ok(())
    }
}
fn options(path: &str, key: &str, parent: &Value) -> &'static [&'static str] {
    match key {
        "type" => match path {
            "/source" => SOURCES,
            "/schedule" => SCHEDULES,
            "/target" => STORAGE_TYPES,
            "" => CONNECTIONS,
            _ => TARGETS,
        },
        "kind" => match text(&parent["type"]) {
            "ms_sql" => &["full", "differential", "log"],
            "hyper_v" => &["full", "incremental"],
            _ => &["full", "incremental", "differential"],
        },
        "mode" if path == "/archive" => &["single", "per_file", "per_source", "per_directory"],
        "mode" if path == "/source" && parent["server_base"] == true => &["dump_dt"],
        "mode" if path == "/source" => &["dump_dt", "copy_file"],
        "mode" => &["all", "within", "since"],
        "field" => &["modified", "created"],
        "format" => &["custom", "plain"],
        "consistency" => &["application", "crash"],
        "when" => &["always", "problems", "errors", "never"],
        "security" => &["tls", "start_tls", "none"],
        _ => &[],
    }
}
fn mutate(s: &mut Client, cx: &mut Context<Client>, f: impl FnOnce(&mut Value)) {
    if let Some(e) = &mut s.editor {
        if let Err(err) = e.capture(cx) {
            s.notice = err.to_string();
            return;
        }
        f(&mut e.draft);
        e.fields.clear();
        s.notice.clear()
    }
}
fn set_field(v: &mut Value, path: &str, value: Value) {
    let Some(field) = v.pointer_mut(path) else {
        return;
    };
    let server_changed = path == "/source/server_base";
    let server_enabled = server_changed && value == true;
    *field = value;
    if v["source"]["type"] == "one_c" {
        let src = &mut v["source"];
        if server_enabled {
            src["mode"] = json!("dump_dt");
        }
        if src["mode"] == "copy_file" {
            src["sessions"]["block"] = json!(false);
        }
        if src["sessions"]["block"] != true || server_changed {
            src["sessions"]["terminate"] = json!(false);
            src["sessions"]["deny_scheduled"] = json!(false);
        }
    }
}

fn choose_value(draft: &mut Value, path: &str, value: Value) {
    if draft.pointer(path) == Some(&value) {
        return;
    }
    let Some(parent) = path.strip_suffix("/type") else {
        return set_field(draft, path, value);
    };
    let area = match parent {
        "/schedule" => "schedule",
        "/source" => "source",
        "" => "connection",
        _ => "target",
    };
    if let Some(field) = draft.pointer_mut(parent) {
        let mut next = template(area, text(&value));
        if area == "connection" {
            next["name"] = field["name"].clone();
            next["id"] = field["id"].clone();
        }
        *field = next;
    }
}

fn dropdown(
    cx: &Context<Client>,
    path: &str,
    current: &Value,
    choices: Vec<(String, Value)>,
    busy: bool,
) -> impl IntoElement {
    let selected = choices.iter().position(|(_, v)| v == current);
    let title = selected.map(|i| choices[i].0.clone()).unwrap_or_else(|| {
        if current.is_null() || current == "" {
            "Выберите…".into()
        } else {
            "Значение недоступно".into()
        }
    });
    let path = path.to_owned();
    let client = cx.weak_entity();
    Button::new(SharedString::from(format!("choice-{path}")))
        .label(title)
        .dropdown_caret(true)
        .disabled(busy)
        .w_full()
        .justify_between()
        .dropdown_menu(move |mut menu, _, _| {
            menu = menu.min_w(px(260.)).max_h(px(320.)).scrollable(true);
            for (i, (name, value)) in choices.iter().enumerate() {
                let active = Some(i) == selected;
                let client = client.clone();
                let path = path.clone();
                let value = value.clone();
                menu = menu.item(PopupMenuItem::new(name.clone()).checked(active).on_click(
                    move |_, _, cx| {
                        let _ = client.update(cx, |s, cx| {
                            if s.busy || active {
                                return;
                            }
                            mutate(s, cx, |v| choose_value(v, &path, value.clone()));
                            if matches!(path.as_str(), "/source/type" | "/source/connection") {
                                if let Some(editor) = &mut s.editor {
                                    editor.databases.clear();
                                }
                            }
                            cx.notify();
                        });
                    },
                ));
            }
            menu
        })
}

fn set(
    cx: &Context<Client>,
    path: &str,
    title: &str,
    value: Value,
    selected: bool,
) -> Stateful<Div> {
    let path = path.to_owned();
    button(
        cx,
        format!("set-{path}-{title}"),
        title.to_owned(),
        selected,
        move |s, _, c| mutate(s, c, |v| set_field(v, &path, value.clone())),
    )
}
impl Client {
    fn go_to_step(&mut self, step: Step, forward: bool, cx: &mut Context<Self>) {
        let Some(e) = &mut self.editor else { return };
        if let Err(err) = e.capture(cx) {
            self.notice = err.to_string();
            return;
        }
        if forward {
            if let Some((invalid, message)) = job_issue(&e.draft) {
                if invalid == e.step {
                    self.notice = message.into();
                    return;
                }
            }
        }
        e.fields.clear();
        e.step = step;
        self.notice.clear();
    }

    fn choose_path(&mut self, ptr: String, directory: bool, cx: &mut Context<Self>) {
        let multiple = ptr.ends_with("/paths");
        let result = cx.prompt_for_paths(PathPromptOptions {
            files: !directory,
            directories: directory,
            multiple,
            prompt: None,
        });
        let epoch = self.epoch;
        self.busy = true;
        cx.spawn(async move |weak, cx| {
            let paths = result.await;
            let _ = weak.update(cx, |s, cx| {
                if s.epoch != epoch {
                    return;
                }
                s.busy = false;
                match paths {
                    Ok(Ok(Some(paths))) => mutate(s, cx, |v| {
                        if let Some(slot) = v.pointer_mut(&ptr) {
                            if let Some(entries) = slot.as_array_mut() {
                                for path in paths {
                                    let item = json!(path.to_string_lossy());
                                    if !entries.contains(&item) {
                                        entries.push(item)
                                    }
                                }
                            } else if let Some(path) = paths.first() {
                                *slot = json!(path.to_string_lossy())
                            }
                        }
                    }),
                    Ok(Ok(None)) => {}
                    _ => s.notice = "Не удалось открыть окно выбора пути".into(),
                }
                cx.notify()
            });
        })
        .detach()
    }
    fn object(&mut self, path: &str, data: &Value, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut col = v_flex().gap_3();
        let Some(map) = data.as_object() else {
            return col;
        };
        let mut keys: Vec<_> = map.keys().map(String::as_str).collect();
        let editor = self.editor.as_ref().expect("редактор открыт");
        let job = editor.form == Form::Job;
        let files = path == "/source" && data["type"] == "files";
        let advanced = editor.advanced;
        if files && !advanced {
            keys.retain(|&key| matches!(key, "type" | "paths" | "kind" | "full_every" | "vss"));
        }
        if files && data["kind"] == "full" {
            keys.retain(|&key| key != "full_every");
        }
        if job && path.is_empty() {
            keys.retain(|key| field_step(key) == editor.step);
            if data["schedule"]["type"] == "manual" {
                keys.retain(|&key| key != "run_missed");
            }
            if list(&self.data.groups).is_empty() && data["group"].is_null() {
                keys.retain(|&key| key != "group");
            }
        }
        if job
            && path == "/source"
            && list(&self.data.connections).is_empty()
            && data["connection"].is_null()
        {
            keys.retain(|&key| key != "connection");
        }
        let sql = path == "/source" && data["type"] == "ms_sql";
        if sql {
            keys.retain(|&key| match key {
                "database" => !text(&data[key]).is_empty(),
                "server" | "user" | "password" => text(&data["connection"]).is_empty(),
                _ => true,
            });
        }
        if job && path == "/archive" && data["enabled"] == false {
            keys.retain(|&key| key == "enabled");
        }
        if job && path == "/source/date_filter" {
            keys.retain(|&key| match key {
                "within_hours" => data["mode"] == "within",
                "since" => data["mode"] == "since",
                "field" => data["mode"] != "all",
                _ => true,
            });
        }
        keys.sort_by_key(|k| match *k {
            "connection" if sql => 2,
            "server" if sql => 3,
            "user" if sql => 4,
            "password" if sql => 5,
            "databases" | "database" if sql => 6,
            "backup_dir" if sql => 7,
            "kind" if sql => 8,
            "mode" if path == "/source/date_filter" => 1,
            "server_base" => 2,
            "ib_path" => 3,
            "mode" if data["type"] == "one_c" => 4,
            "sessions" => 10,
            "terminate" => 2,
            "block" => 1,
            "name" => 0,
            "type" => 1,
            "enabled" => 2,
            "source" => 3,
            "destinations" => 4,
            "paths" | "path" | "url" | "target" | "jobs" => 5,
            "connection" | "schedule" => 6,
            "archive" => 7,
            "retention" => 8,
            _ => 9,
        });
        for k in keys {
            if path == "/target" && data["type"] == "telegram" {
                let pending = !data["flow"].is_null();
                if matches!(k, "flow" | "two_factor" | "account")
                    || (matches!(k, "api_id" | "api_hash")
                        && self.data.status["telegram_app"] == true)
                    || (matches!(k, "api_id" | "api_hash" | "phone" | "channel") && pending)
                    || (k == "login_code" && (!pending || data["two_factor"] == true))
                    || (k == "cloud_password" && data["two_factor"] != true)
                {
                    continue;
                }
            }
            let server = self
                .editor
                .as_ref()
                .is_some_and(|e| e.draft["source"]["server_base"] == true);
            if (k == "sessions" && data["mode"] == "copy_file")
                || (path == "/source/sessions"
                    && ((k != "block" && data["block"] != true)
                        || (k == "deny_scheduled" && !server)))
            {
                continue;
            }
            if k == "id" {
                continue;
            }
            if matches!(k, "archive" | "destinations" | "retention")
                && matches!(
                    text(&data["source"]["type"]),
                    "one_c_update" | "one_c_download"
                )
            {
                continue;
            }
            let val = &data[k];
            let p = format!("{path}/{k}");
            let title = match (k, path) {
                ("name", "") if job => "Название задания",
                ("attempts", "") if job => "Попыток на шаг (0 — по умолчанию)",
                ("restarts", "") if job => "Перезапуски при ошибке (0 — не перезапускать)",
                ("type", "/source") => "Что нужно сделать?",
                ("type", "/schedule") => "Когда запускать?",
                ("enabled", "/archive") => "Создавать архив 7-Zip",
                ("enabled", "") if job => "Задание включено",
                ("retention", "") => "Сколько копий хранить",
                ("paths", "/source") if data["type"] == "files" => "Файлы и папки для копирования",
                ("user", _) if sql => "Логин SQL Server (пусто — вход через Windows)",
                ("backup_dir", _) if sql => "Временная папка на SQL Server",
                ("days", "/schedule") if data["type"] == "weekly" => "Дни недели",
                ("days", "/schedule") => "Числа месяца (1–31)",
                ("times", "/schedule") => "Время запуска (чч:мм, по одному на строку)",
                ("api_id", "/target") => "API ID (my.telegram.org)",
                ("api_hash", "/target") => "API Hash",
                ("channel", "/target") => {
                    "ID своего приватного канала (пусто — создать SteadyBackup)"
                }
                ("phone", "/target") => "Телефон с кодом страны (+…), для QR не нужен",
                ("login_code", "/target") => "Код из Telegram",
                ("cloud_password", "/target") => "Облачный пароль Telegram (2FA)",
                ("type", _) => "Тип",
                ("ib_path", _) if server => r"Сервер и база (сервер\имя или сервер:порт\имя)",
                ("to", "/email") => "Получатели",
                ("from", "/email") => "Отправитель",
                ("from", "/schedule") => "Начало окна (чч:мм:сс)",
                ("to", "/schedule") => "Конец окна (чч:мм:сс)",
                _ => label(k),
            };
            let header = div()
                .text_sm()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.to_owned());
            let mut row = v_flex().gap_2().flex_shrink_0().child(header);
            let opts = options(path, k, data);
            if k == "days" && path == "/schedule" && data["type"] == "weekly" {
                let mut days = h_flex().gap_1().flex_wrap();
                for (day, title) in [
                    ("Mon", "Пн"),
                    ("Tue", "Вт"),
                    ("Wed", "Ср"),
                    ("Thu", "Чт"),
                    ("Fri", "Пт"),
                    ("Sat", "Сб"),
                    ("Sun", "Вс"),
                ] {
                    let mut next = val.clone();
                    let selected = list(val).iter().any(|v| v == day);
                    toggle_choice(&mut next, day);
                    days = days.child(set(cx, &p, title, next, selected));
                }
                row = row.child(days);
            } else if k == "server_base" || !opts.is_empty() {
                let choices = if k == "server_base" {
                    vec![
                        ("Файловая".into(), json!(false)),
                        ("Клиент-серверная".into(), json!(true)),
                    ]
                } else {
                    opts.iter()
                        .map(|&opt| (label(opt).to_owned(), json!(opt)))
                        .collect()
                };
                row = row.child(dropdown(cx, &p, val, choices, self.busy));
            } else if matches!(k, "ssh" | "proxy")
                || (path.is_empty() && matches!(k, "email" | "telegram"))
            {
                if val.is_null() {
                    row = row.child(set(cx, &p, "Настроить", optional(k), false))
                } else {
                    row = row.child(panel(cx).child(self.object(&p, val, w, cx)).child(set(
                        cx,
                        &p,
                        "Убрать",
                        Value::Null,
                        false,
                    )))
                }
            } else if val.is_object() {
                row = row.child(panel(cx).child(self.object(&p, val, w, cx)))
            } else if matches!(k, "destinations" | "its_accounts" | "configurations") {
                for (i, item) in list(val).iter().enumerate() {
                    let ptr = p.clone();
                    row = row.child(
                        panel(cx)
                            .child(self.object(&format!("{p}/{i}"), item, w, cx))
                            .child(button(
                                cx,
                                format!("remove-{p}-{i}"),
                                "Убрать",
                                false,
                                move |s, _, c| {
                                    mutate(s, c, |v| {
                                        if let Some(a) =
                                            v.pointer_mut(&ptr).and_then(Value::as_array_mut)
                                        {
                                            a.remove(i);
                                        }
                                    })
                                },
                            )),
                    )
                }
                let value = optional(k);
                row = row.child(button(
                    cx,
                    format!("append-{p}"),
                    if k == "destinations" {
                        "+ Добавить назначение"
                    } else {
                        "+ Добавить"
                    },
                    false,
                    move |s, _, c| {
                        mutate(s, c, |v| {
                            if let Some(a) = v.pointer_mut(&p).and_then(Value::as_array_mut) {
                                a.push(value.clone())
                            }
                        })
                    },
                ))
            } else if k == "jobs" {
                let mut choices = h_flex().gap_1().flex_wrap();
                for job in list(&self.data.jobs) {
                    let id = &job["id"];
                    let mut next = list(val).to_vec();
                    let index = next.iter().position(|v| v == id);
                    let mut title = text(&job["name"]).to_string();
                    if let Some(i) = index {
                        next.remove(i);
                        title = format!("{}. {title}", i + 1)
                    } else {
                        next.push(id.clone())
                    }
                    choices =
                        choices.child(set(cx, &p, &title, Value::Array(next), index.is_some()))
                }
                row = row
                    .child("Выберите задания в порядке запуска. Они перейдут в эту группу.")
                    .child(choices)
            } else if matches!(k, "storage" | "connection" | "group") {
                let values = match k {
                    "storage" => &self.data.stores,
                    "connection" => &self.data.connections,
                    _ => &self.data.groups,
                };
                let mut choices = Vec::new();
                if k != "storage" {
                    choices.push(("Без привязки".into(), Value::Null));
                }
                for choice in list(values) {
                    choices.push((text(&choice["name"]).to_owned(), choice["id"].clone()));
                }
                if choices.is_empty() {
                    row = row.child("Сначала добавьте хранилище в разделе «Хранилища».");
                } else {
                    row = row.child(dropdown(cx, &p, val, choices, self.busy));
                }
            } else if let Some(b) = val.as_bool() {
                row = h_flex().flex_shrink_0().child(
                    Checkbox::new(SharedString::from(format!("check-{p}")))
                        .label(title.to_owned())
                        .checked(b)
                        .disabled(self.busy)
                        .on_click(cx.listener(move |s, checked: &bool, _, cx| {
                            if !s.busy {
                                mutate(s, cx, |v| set_field(v, &p, json!(*checked)));
                                cx.notify();
                            }
                        })),
                )
            } else {
                let hidden = secret(k);
                let saved = hidden && !text(val).is_empty();
                let field = self
                    .editor
                    .as_mut()
                    .expect("редактор открыт")
                    .fields
                    .entry(p.clone())
                    .or_insert_with(|| {
                        let value = if hidden || val.is_null() {
                            String::new()
                        } else if val.is_array() {
                            list(val)
                                .iter()
                                .map(|x| {
                                    x.as_str()
                                        .map(str::to_owned)
                                        .unwrap_or_else(|| x.to_string())
                                })
                                .collect::<Vec<_>>()
                                .join("\n")
                        } else if val.is_number() {
                            val.to_string()
                        } else {
                            text(val).to_owned()
                        };
                        cx.new(|cx| {
                            let mut field =
                                InputState::new(w, cx).masked(hidden).placeholder(if saved {
                                    "Сохранено • введите для замены"
                                } else if val.is_array() {
                                    "По одному значению на строку"
                                } else {
                                    ""
                                });
                            if val.is_array() {
                                field = field.multi_line(true).auto_grow(2, 7)
                            }
                            field.default_value(value)
                        })
                    });
                let mut controls = h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(field)));
                if matches!(
                    k,
                    "work_dir" | "backup_dir" | "updates_dir" | "template_dir" | "platform_dir"
                ) || (k == "ib_path" && !server)
                    || (k == "path" && matches!(text(&data["type"]), "local" | "smb"))
                    || (k == "paths" && data["type"] == "files")
                {
                    let path = p.clone();
                    controls = controls.child(button(
                        cx,
                        format!("dir-{p}"),
                        "Папка…",
                        false,
                        move |s, _, cx| s.choose_path(path.clone(), true, cx),
                    ));
                }
                if matches!(
                    k,
                    "platform_exe" | "pg_dump" | "gbak" | "names_from" | "key_file"
                ) || (k == "paths" && data["type"] == "files")
                {
                    let path = p.clone();
                    controls = controls.child(button(
                        cx,
                        format!("file-{p}"),
                        "Файл…",
                        false,
                        move |s, _, cx| s.choose_path(path.clone(), false, cx),
                    ));
                }
                if saved {
                    controls = controls.child(set(
                        cx,
                        &p,
                        "Очистить",
                        if k == "bot_token" {
                            json!("")
                        } else {
                            Value::Null
                        },
                        false,
                    ))
                }
                row = row.child(controls)
            }
            if k == "databases" && matches!(text(&data["type"]), "ms_sql" | "postgresql" | "mysql")
            {
                let mut choices = h_flex().gap_1().flex_wrap().child(button(
                    cx,
                    "list_databases",
                    "Загрузить список баз",
                    false,
                    |s, _, cx| s.send_editor("list_databases", cx),
                ));
                for (i, name) in self
                    .editor
                    .as_ref()
                    .into_iter()
                    .flat_map(|e| &e.databases)
                    .enumerate()
                {
                    let name = name.clone();
                    let selected = list(val).iter().any(|v| v == &name);
                    choices = choices.child(button(
                        cx,
                        format!("db-{i}"),
                        name.clone(),
                        selected,
                        move |s, _, cx| {
                            mutate(s, cx, |v| {
                                toggle_choice(&mut v["source"]["databases"], &name);
                            });
                        },
                    ));
                }
                row = row.child(choices);
            }
            let hint = match (path, k) {
                ("/source", "backup_dir") if sql => Some(r"Создайте папку заранее. SQL Server должен записывать в неё, а служба SteadyBackup — читать и удалять файлы. Для разных компьютеров укажите общий путь, например \\SERVER\Backup."),
                ("/source", "databases") if sql && text(&data["database"]).is_empty() =>
                    Some("Оставьте список пустым для всех доступных пользовательских баз или укажите нужные по одной на строку."),
                ("", "destinations") => Some("Для Telegram выберите «Хранилище», затем нужное хранилище Telegram. На шаге «Архив и хранение» задайте пароль 7-Zip."),
                ("", "retention") => Some("0 отключает соответствующее ограничение. Если везде 0, старые копии остаются в хранилище."),
                _ => None,
            };
            if let Some(hint) = hint {
                row = row.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(hint),
                );
            }
            col = col.child(row);
            if k == "terminate" {
                col=col.child(div().text_sm().text_color(cx.theme().warning).child(if server{
                    "Сеансы будут завершены сразу через RAC. Несохранённые данные могут быть потеряны."
                }else{
                    "Будут закрыты локальные клиенты 1С с точным путём /F. Несохранённые данные могут быть потеряны. Удалённые пользователи должны выйти сами."
                }));
            }
            if k == "sessions" && val["block"] == true {
                col=col.child(div().text_sm().text_color(cx.theme().muted_foreground).child("Если сеансы останутся, выгрузка отменится. Исходная блокировка восстанавливается автоматически. Пустой код разрешения создаётся на время выгрузки."));
            }
        }
        if files {
            col = col.child(button(
                cx,
                "file-options",
                if advanced {
                    "Скрыть дополнительные параметры"
                } else {
                    "Дополнительно: маски, даты и WebDAV"
                },
                false,
                |s, _, cx| {
                    if let Some(e) = &mut s.editor {
                        match e.capture(cx) {
                            Ok(()) => {
                                e.fields.clear();
                                e.advanced = !e.advanced;
                                s.notice.clear();
                            }
                            Err(err) => s.notice = err.to_string(),
                        }
                    }
                },
            ));
        }
        col
    }
    fn send_editor(&mut self, cmd: &str, cx: &mut Context<Self>) {
        let Some(e) = &mut self.editor else { return };
        if let Err(err) = e.capture(cx) {
            self.notice = err.to_string();
            return;
        }
        let mut v = e.draft.clone();
        if matches!(
            text(&v["source"]["type"]),
            "one_c_update" | "one_c_download"
        ) && v["id"] == NIL
        {
            v["destinations"] = json!([]);
        }
        let query = match cmd {
            "save" => {
                if v["source"]["type"] == "one_c"
                    && (v["source"]["server_base"] == true
                        || v["source"]["sessions"]["block"] == true)
                    && self.data.status["onec_sessions"] != true
                {
                    self.notice="Обновите службу SteadyBackup для управления сеансами и выгрузки серверных баз.".into();
                    return;
                }
                if e.form == Form::Job {
                    if let Some((step, message)) = job_issue(&v) {
                        if e.step != step {
                            e.fields.clear();
                            e.step = step;
                        }
                        self.notice = message.into();
                        return;
                    }
                }
                e.form.save(v)
            }
            "email" | "telegram" => json!({"cmd":"test_notify","channel":cmd,"settings":v}),
            "telegram_chats" => json!({"cmd":cmd,"bot_token":v["telegram"]["bot_token"]}),
            "test_storage" => json!({"cmd":cmd,"storage":Form::Storage.save(v)["storage"]}),
            "telegram_qr_start" | "telegram_start" if self.data.status["telegram_app"] == true => {
                let mut request = json!({"cmd":cmd,"channel":v["target"]["channel"]});
                if cmd == "telegram_start" {
                    request["phone"] = v["target"]["phone"].clone();
                }
                request
            }
            "telegram_qr_start" => {
                let t = &v["target"];
                json!({"cmd":cmd,"api_id":t["api_id"],"api_hash":t["api_hash"],"channel":t["channel"]})
            }
            "telegram_start" => {
                let t = &v["target"];
                json!({"cmd":cmd,"api_id":t["api_id"],"api_hash":t["api_hash"],"phone":t["phone"],"channel":t["channel"]})
            }
            "telegram_finish" => {
                let t = &v["target"];
                json!({"cmd":cmd,"flow":t["flow"],"value":if t["two_factor"]==true{&t["cloud_password"]}else{&t["login_code"]}})
            }
            "gdrive_auth_start" => json!({"cmd":cmd,"client_id":v["target"]["client_id"]}),
            "list_its_configurations" => {
                json!({"cmd":cmd,"username":v["source"]["its_accounts"][0]["username"],"password":v["source"]["its_accounts"][0]["password"],"proxy":v["source"]["proxy"],"insecure_tls":v["source"]["insecure_tls"]})
            }
            _ => json!({"cmd":cmd,"source":v["source"]}),
        };
        if cmd == "list_databases" {
            e.databases.clear();
        }
        self.request(query, cx)
    }
    pub fn render_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(e) = &self.editor else { return div() };
        if let Some(rows) = &e.qr {
            return qr_panel(rows, cx);
        }
        let data = e.draft.clone();
        let job = e.form == Form::Job;
        let mut layout = v_flex().flex_1().min_h_0().gap_3();
        let mut actions = h_flex().gap_2().flex_wrap();
        let mut next = None;
        let mut scroll_id = "edit-scroll".to_owned();
        if job {
            let steps = job_steps(&data);
            let index = steps.iter().position(|&step| step == e.step).unwrap_or(0);
            scroll_id = format!("job-scroll-{index}");
            let mut tabs = h_flex().gap_2().flex_wrap();
            for (i, &step) in steps.iter().enumerate() {
                tabs = tabs.child(button(
                    cx,
                    format!("step-{i}"),
                    format!("{}. {}", i + 1, step.title()),
                    i == index,
                    move |s, _, cx| s.go_to_step(step, false, cx),
                ));
            }
            layout = layout.child(tabs);
            if index > 0 {
                let prev = steps[index - 1];
                actions =
                    actions.child(button(cx, "prev", "Назад", false, move |s, _, cx| {
                        s.go_to_step(prev, false, cx)
                    }));
            }
            next = steps.get(index + 1).copied();
            if let Some(step) = next {
                actions = actions.child(button(
                    cx,
                    "next",
                    format!("Далее: {}", step.title()),
                    true,
                    move |s, _, cx| s.go_to_step(step, true, cx),
                ));
            }
        }
        if next.is_none() || data["id"] != NIL {
            actions = actions.child(button(
                cx,
                "save",
                "Сохранить",
                next.is_none(),
                |s, _, c| s.send_editor("save", c),
            ));
        }
        actions = actions.child(button(cx, "discard", "Отмена", false, |s, _, _| {
            if let Some(e) = &mut s.editor {
                e.cancel_login();
            }
            s.editor = None;
            s.notice.clear()
        }));
        let mut extra = vec![];
        match e.form {
            Form::Job if e.step == Step::Source => match text(&data["source"]["type"]) {
                "hyper_v" => extra.push(("list_vms", "Список ВМ")),
                "ssh_files" => extra.push(("check_ssh_paths", "Проверить пути")),
                "one_c" | "one_c_update" => extra.push(("find1c", "Найти платформу")),
                "one_c_download" => {
                    extra.push(("list_its_configurations", "Доступные конфигурации"))
                }
                _ => {}
            },
            Form::Storage => {
                extra.push(("test_storage", "Проверить"));
                if data["target"]["type"] == "telegram" {
                    if data["target"]["flow"].is_null() {
                        extra.push(("telegram_qr_start", "Войти по QR"));
                        extra.push(("telegram_start", "Получить код"))
                    } else {
                        extra.push(("telegram_finish", "Подтвердить вход"));
                        actions = actions.child(button(
                            cx,
                            "tg-reset",
                            "Начать заново",
                            false,
                            |s, _, cx| {
                                if let Some(e) = &mut s.editor {
                                    e.cancel_login();
                                }
                                mutate(s, cx, |v| {
                                    let t = &mut v["target"];
                                    t["flow"] = Value::Null;
                                    t["two_factor"] = json!(false);
                                    t["login_code"] = json!("");
                                    t["cloud_password"] = json!("");
                                })
                            },
                        ));
                    }
                }
                if data["target"]["type"] == "google_drive" {
                    extra.push(("gdrive_auth_start", "Войти в Google"))
                }
            }
            Form::Notify => {
                if !data["email"].is_null() {
                    extra.push(("email", "Тест почты"))
                }
                if !data["telegram"].is_null() {
                    extra.extend([("telegram", "Тест Telegram"), ("telegram_chats", "Чаты")])
                }
            }
            _ => {}
        }
        for (cmd, title) in extra {
            actions = actions.child(button(cx, cmd, title, false, move |s, _, c| {
                s.send_editor(cmd, c)
            }))
        }
        let mut fields = self.object("", &data, w, cx);
        if data["target"]["type"] == "telegram" {
            let status = if data["target"]["account"] == NIL {
                "Вход не выполнен."
            } else {
                "Аккаунт подключён. Для замены выполните вход повторно."
            };
            let hint = if self.data.status["telegram_app"] == true {
                "Нажмите «Войти по QR». Телефон нужен только для входа по коду."
            } else {
                "В этой сборке укажите API ID и API Hash. Телефон нужен только для входа по коду."
            };
            fields = fields.child(format!(
                "{status} {hint} Для архива 7-Zip задайте пароль в задании."
            ));
        }
        let content = div()
            .id(SharedString::from(scroll_id))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .child(panel(cx).child(fields));
        if job {
            layout.child(content).child(actions)
        } else {
            layout.child(actions).child(content)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        field_step, job_issue, job_steps, json, parse, template, toggle_choice, Form, Step, Value,
        SOURCES,
    };

    #[test]
    fn sftp_probe_only_fills_empty_key_for_tested_server() {
        let mut target = template("target", "sftp");
        target["host"] = json!("backup.example");
        let probe = super::SftpProbe::new(&target).unwrap();
        let key = format!("SHA256:{}", "A".repeat(43));
        assert!(!probe.apply(&mut target, ""));
        assert!(!probe.apply(&mut target, "invalid"));
        target["port"] = json!(2222);
        assert!(!probe.apply(&mut target, &key));
        target["port"] = json!(22);
        target["host"] = json!("other.example");
        assert!(!probe.apply(&mut target, &key));
        target["host"] = json!("backup.example");
        assert!(target["host_key"].is_null());
        assert!(probe.apply(&mut target, &key));
        assert!(super::SftpProbe::new(&target).is_none());
        assert!(!probe.apply(&mut target, &format!("SHA256:{}", "B".repeat(43))));
        assert_eq!(target["host_key"], key);
        let q = Form::Storage.save(json!({"target":target}));
        assert_eq!(q["storage"]["target"]["host_key"], key);
        assert!(super::SftpProbe::new(&template("target", "local")).is_none());
    }

    #[test]
    fn single_choice_keeps_values_and_rebuilds_only_changed_types() {
        let mut job = Form::Job.edit(Value::Null);
        job["source"]["paths"] = json!(["docs"]);
        super::choose_value(&mut job, "/source/type", json!("files"));
        assert_eq!(job["source"]["paths"], json!(["docs"]));
        super::choose_value(&mut job, "/source/type", json!("one_c"));
        assert_eq!(job["source"], template("source", "one_c"));
        super::choose_value(&mut job, "/source/server_base", json!(true));
        assert_eq!(job["source"]["server_base"], true);
        super::choose_value(&mut job, "/schedule/type", json!("weekly"));
        assert_eq!(job["schedule"], template("schedule", "weekly"));
        super::choose_value(&mut job, "/destinations/0/type", json!("storage"));
        super::choose_value(&mut job, "/destinations/0/storage", json!("id-1"));
        assert_eq!(job["destinations"][0]["storage"], "id-1");
        let mut conn = json!({"id":"a","name":"Сервер","type":"ms_sql"});
        super::choose_value(&mut conn, "/type", json!("postgresql"));
        assert_eq!(conn["id"], "a");
        assert_eq!(conn["name"], "Сервер");
        assert_eq!(conn["type"], "postgresql");
    }

    #[test]
    fn checkbox_updates_only_its_field_and_resets_dependent_options() {
        let mut job = Form::Job.edit(Value::Null);
        super::set_field(&mut job, "/archive/enabled", json!(false));
        assert_eq!(job["archive"]["enabled"], false);
        assert_eq!(job["enabled"], true);
        super::set_field(&mut job, "/archive/enabled", json!(true));
        assert_eq!(job["archive"]["enabled"], true);
        job["source"] = template("source", "one_c");
        job["source"]["sessions"] = json!({"block":true,"terminate":true,"deny_scheduled":true});
        super::set_field(&mut job, "/source/sessions/block", json!(false));
        assert_eq!(job["source"]["sessions"]["terminate"], false);
        assert_eq!(job["source"]["sessions"]["deny_scheduled"], false);
    }

    #[test]
    fn choices_keep_typed_names_and_weekdays() {
        let mut names = json!(["Учёт"]);
        toggle_choice(&mut names, "Склад");
        assert_eq!(names, json!(["Учёт", "Склад"]));
        toggle_choice(&mut names, "Учёт");
        assert_eq!(names, json!(["Склад"]));
        let mut job = Form::Job.edit(json!({
            "name":"Обновление", "source":{"type":"one_c_update"}, "destinations":[]
        }));
        job["schedule"] = template("schedule", "weekly");
        toggle_choice(&mut job["schedule"]["days"], "Mon");
        assert_eq!(job_issue(&job).unwrap().0, Step::Schedule);
        toggle_choice(&mut job["schedule"]["days"], "Fri");
        assert!(job_issue(&job).is_none());
        serde_json::from_value::<steady_core::Job>(job).unwrap();
    }

    #[test]
    fn job_steps_cover_fields_and_skip_unused_destinations() {
        let mut job = Form::Job.edit(Value::Null);
        for kind in SOURCES {
            job["source"] = template("source", kind);
            let steps = job_steps(&job);
            assert_eq!(steps.first(), Some(&Step::Source));
            assert_eq!(steps.last(), Some(&Step::Schedule));
            for key in job.as_object().unwrap().keys().filter(|k| *k != "id") {
                let skipped = matches!(*kind, "one_c_update" | "one_c_download")
                    && matches!(key.as_str(), "archive" | "retention" | "destinations");
                assert_eq!(steps.contains(&field_step(key)), !skipped, "{kind}: {key}");
            }
        }
    }

    #[test]
    fn job_errors_point_to_the_right_step() {
        let mut job = Form::Job.edit(json!({"name":"Учёт"}));
        assert_eq!(job_issue(&job).unwrap().0, Step::Source);
        job["source"] = template("source", "ms_sql");
        job["source"]["server"] = json!("SERVER");
        assert!(job_issue(&job).unwrap().1.contains("SQL Server"));
        job["source"]["backup_dir"] = json!(r"D:\Backup");
        assert_eq!(job_issue(&job).unwrap().0, Step::Destination);
        job["destinations"][0]["path"] = json!(r"E:\Copies");
        assert!(job_issue(&job).is_none());
        job["source"] = template("source", "one_c_update");
        job["destinations"] = json!([]);
        assert!(job_issue(&job).is_none());
    }
    #[test]
    fn parse_form_values() {
        assert_eq!(
            parse(&json!("dpapi:stored"), "password", "").unwrap(),
            "dpapi:stored"
        );
        assert_eq!(parse(&Value::Null, "port", "").unwrap(), Value::Null);
        assert_eq!(
            parse(&json!([]), "times", "08:00\n14:00").unwrap(),
            json!(["08:00:00", "14:00:00"])
        );
        assert_eq!(parse(&json!([1]), "days", "2\n30").unwrap(), json!([2, 30]));
        assert!(parse(&json!([1]), "days", "32").is_err());
        assert!(parse(&json!(5), "level", "abc").is_err());
    }
}
