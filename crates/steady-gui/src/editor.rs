use super::*;
use anyhow::{ensure, Context as _, Result};
use std::collections::HashMap;
use views::{button, panel};

pub struct Editor {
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
impl Editor {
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
        move |s, _, c| {
            mutate(s, c, |v| {
                if let Some(field) = v.pointer_mut(&path) {
                    *field = value.clone();
                    if v["source"]["type"] == "one_c" {
                        let src = &mut v["source"];
                        if path == "/source/server_base" && value == true {
                            src["mode"] = json!("dump_dt")
                        }
                        if src["mode"] == "copy_file" {
                            src["sessions"]["block"] = json!(false)
                        }
                        if src["sessions"]["block"] != true || path == "/source/server_base" {
                            src["sessions"]["terminate"] = json!(false);
                            src["sessions"]["deny_scheduled"] = json!(false);
                        }
                    }
                }
            })
        },
    )
}
impl Client {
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
        keys.sort_by_key(|k| match *k {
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
                    || (matches!(k, "api_id" | "api_hash") && self.data.status["telegram_app"] == true)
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
            if k == "server_base" {
                row = row.child(
                    h_flex()
                        .gap_2()
                        .child(set(cx, &p, "Файловая", json!(false), !server))
                        .child(set(cx, &p, "Клиент-серверная", json!(true), server)),
                );
            } else if !opts.is_empty() {
                let mut choices = h_flex().gap_1().flex_wrap();
                for &option in opts {
                    if k == "type" {
                        let area = match path {
                            "/schedule" => "schedule",
                            "/source" => "source",
                            "" => "connection",
                            _ => "target",
                        };
                        let selected = val == option;
                        let ptr = path.to_owned();
                        choices = choices.child(button(
                            cx,
                            format!("{p}-{option}"),
                            label(option).to_owned(),
                            selected,
                            move |s, _, c| {
                                if selected {
                                    return;
                                }
                                mutate(s, c, |v| {
                                    if let Some(field) = v.pointer_mut(&ptr) {
                                        let mut next = template(area, option);
                                        if area == "connection" {
                                            next["name"] = field["name"].clone();
                                            next["id"] = field["id"].clone()
                                        }
                                        *field = next;
                                    }
                                })
                            },
                        ))
                    } else {
                        choices =
                            choices.child(set(cx, &p, label(option), json!(option), val == option))
                    }
                }
                row = row.child(choices)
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
                    "+ Добавить",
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
                let mut choices = h_flex().gap_1().flex_wrap();
                if k != "storage" {
                    choices = choices.child(set(cx, &p, "Без привязки", Value::Null, val.is_null()))
                }
                for choice in list(values) {
                    choices = choices.child(set(
                        cx,
                        &p,
                        text(&choice["name"]),
                        choice["id"].clone(),
                        choice["id"] == *val,
                    ))
                }
                row = row.child(choices)
            } else if let Some(b) = val.as_bool() {
                row = h_flex()
                    .gap_2()
                    .child(set(cx, &p, if b { "✓ Да" } else { "Нет" }, json!(!b), b))
                    .child(title.to_owned())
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
                if e.form == Form::Job
                    && v["source"]["type"] == "files"
                    && list(&v["source"]["paths"]).is_empty()
                {
                    self.notice = "Укажите файлы или папки для копирования".into();
                    return;
                }
                if e.form == Form::Job
                    && list(&v["destinations"]).iter().any(|d| {
                        matches!(text(&d["type"]), "local" | "smb")
                            && text(&d["path"]).trim().is_empty()
                    })
                {
                    self.notice = "Укажите путь назначения".into();
                    return;
                }
                if e.form == Form::Job
                    && !matches!(
                        text(&v["source"]["type"]),
                        "one_c_update" | "one_c_download"
                    )
                    && list(&v["destinations"]).is_empty()
                {
                    self.notice = "Добавьте назначение".into();
                    return;
                }
                e.form.save(v)
            }
            "email" | "telegram" => json!({"cmd":"test_notify","channel":cmd,"settings":v}),
            "telegram_chats" => json!({"cmd":cmd,"bot_token":v["telegram"]["bot_token"]}),
            "test_storage" => json!({"cmd":cmd,"storage":Form::Storage.save(v)["storage"]}),
            "telegram_qr_start" | "telegram_start" if self.data.status["telegram_app"] == true => {
                let mut request=json!({"cmd":cmd,"channel":v["target"]["channel"]});
                if cmd=="telegram_start" {
                    request["phone"]=v["target"]["phone"].clone();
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
        self.request(query, cx)
    }
    pub fn render_editor(&mut self, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let Some(e) = &self.editor else { return div() };
        if let Some(rows) = &e.qr {
            return qr_panel(rows, cx);
        }
        let data = e.draft.clone();
        let mut actions = h_flex()
            .gap_2()
            .flex_wrap()
            .child(button(cx, "save", "Сохранить", true, |s, _, c| {
                s.send_editor("save", c)
            }))
            .child(button(cx, "discard", "Отмена", false, |s, _, _| {
                if let Some(e) = &mut s.editor {
                    e.cancel_login();
                }
                s.editor = None;
                s.notice.clear()
            }));
        let mut extra = vec![];
        match e.form {
            Form::Job => match text(&data["source"]["type"]) {
                "ms_sql" | "postgresql" | "mysql" => extra.push(("list_databases", "Список баз")),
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
            fields=fields.child(format!("{status} {hint} Для архива 7-Zip задайте пароль в задании."));
        }
        v_flex().flex_1().min_h_0().gap_3().child(actions).child(
            div()
                .id("edit-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(panel(cx).child(fields)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{json, parse, Value};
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
