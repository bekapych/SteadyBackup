#![windows_subsystem = "windows"]
mod editor;
mod ipc;
mod labels;
mod model;
mod native;
mod password;
mod transfer;
mod views;

use gpui::{prelude::*, Context, *};
use gpui_component::{
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex, ActiveTheme, Root,
};
use labels::label;
use model::{list, *};
use password::Action;
use serde_json::{json, Value};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Page {
    Home,
    Jobs,
    Groups,
    Stores,
    Connections,
    History,
    Settings,
    Password,
}
use Page::*;
#[derive(Default)]
struct Snapshot {
    status: Value,
    jobs: Value,
    groups: Value,
    stores: Value,
    connections: Value,
    history: Value,
    work: Value,
    update: Value,
}
impl Snapshot {
    fn fetch() -> anyhow::Result<Self> {
        let query = |cmd: &str| ipc::call(json!({"cmd":cmd}));
        Ok(Self {
            status: query("status")?,
            jobs: query("list_jobs")?,
            groups: query("list_groups")?,
            stores: query("list_storages")?,
            connections: query("list_connections")?,
            history: ipc::call(json!({"cmd":"history","limit":200}))?,
            work: query("get_settings")?,
            update: query("update_status")?,
        })
    }
}
struct Client {
    page: Page,
    data: Snapshot,
    offline: String,
    notice: String,
    locked: bool,
    protected: bool,
    legacy: bool,
    busy: bool,
    refreshing: bool,
    epoch: u64,
    passwords: [Entity<InputState>; 3],
    search: Entity<InputState>,
    table: views::Table,
    editor: Option<editor::Editor>,
    confirm: Option<(String, Value)>,
    telegram: Option<Value>,
}

fn input(window: &mut Window, cx: &mut App, prompt: &str, secret: bool) -> Entity<InputState> {
    cx.new(|cx| {
        InputState::new(window, cx)
            .masked(secret)
            .placeholder(prompt.to_owned())
    })
}
impl Client {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let enabled = password::protection();
        let (protected, legacy) = enabled.as_ref().copied().unwrap_or((true, false));
        let passwords = Self::password_inputs(window, cx);
        let search = input(window, cx, "Поиск по названию", false);
        cx.subscribe(&search, |_, _, _: &InputEvent, cx| cx.notify())
            .detach();
        let mut this = Self {
            page: Home,
            data: Snapshot::default(),
            offline: "Подключение…".into(),
            notice: enabled.err().map(|e| e.to_string()).unwrap_or_default(),
            locked: protected,
            protected,
            legacy,
            busy: false,
            refreshing: false,
            epoch: 0,
            passwords,
            search,
            table: views::Table::default(),
            editor: None,
            confirm: None,
            telegram: None,
        };
        if protected {
            this.passwords[0].update(cx, |v, cx| v.focus(window, cx))
        } else {
            this.refresh(cx)
        }
        cx.spawn_in(window, async move |weak, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            if weak.upgrade().is_none() {
                break;
            }
            if native::take_lock() {
                let _ = weak.update_in(cx, |s, w, cx| s.lock(w, cx));
            }
        })
        .detach();
        cx.spawn_in(window, async move |weak, cx| loop {
            cx.background_executor().timer(Duration::from_secs(5)).await;
            let Ok(Some((epoch, protected))) = weak.update(cx, |s, _| {
                (!s.locked && !(s.page == Password && s.busy)).then_some((s.epoch, s.protected))
            }) else {
                if weak.upgrade().is_none() {
                    break;
                }
                continue;
            };
            let revoked = cx
                .background_executor()
                .spawn(async move { password::revoked(protected) })
                .await;
            let _ = weak.update_in(cx, |s, w, cx| {
                if s.epoch != epoch || (s.busy && s.page == Password) {
                    return;
                }
                if revoked {
                    s.relock(w, cx);
                } else if s.editor.is_none() && !s.busy {
                    s.refresh(cx)
                }
            });
        })
        .detach();
        this
    }

    fn password_inputs(window: &mut Window, cx: &mut Context<Self>) -> [Entity<InputState>; 3] {
        let passwords = ["Текущий пароль", "Новый пароль", "Повторите пароль"]
            .map(|p| input(window, cx, p, true));
        for field in &passwords {
            cx.subscribe_in(field, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    if this.locked {
                        this.submit(Action::Unlock, window, cx)
                    } else if this.page == Password {
                        this.submit(Action::Save, window, cx)
                    }
                }
            })
            .detach();
        }
        passwords
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.locked || self.refreshing {
            return;
        }
        self.refreshing = true;
        let epoch = self.epoch;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async { Snapshot::fetch() })
                .await;
            let _ = weak.update(cx, |s, cx| {
                s.refreshing = false;
                if epoch != s.epoch || s.locked {
                    return;
                }
                match result {
                    Ok(d) => {
                        s.data = d;
                        s.offline.clear()
                    }
                    Err(e) => {
                        s.offline = e.to_string();
                        s.data = Snapshot::default()
                    }
                }
                cx.notify()
            });
        })
        .detach();
    }
    fn admin(&self) -> bool {
        self.data.status["admin"] == true
    }
    fn clear_passwords(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // Уничтожаем и историю отмены ввода перед следующим входом.
        self.passwords = Self::password_inputs(w, cx);
    }
    fn navigate(&mut self, page: Page, w: &mut Window, cx: &mut Context<Self>) {
        self.page = page;
        self.telegram = None;
        self.table.selected = None;
        if let Some(e) = &mut self.editor {
            e.cancel_login();
        }
        self.editor = None;
        self.confirm = None;
        self.notice.clear();
        self.clear_passwords(w, cx);
        self.search.update(cx, |v, cx| v.set_value("", w, cx));
        cx.notify();
    }
    fn lock(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if !self.protected && matches!(password::protection(), Ok((false, _))) {
            self.clear_passwords(w, cx);
            return;
        }
        self.relock(w, cx)
    }
    fn relock(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        ipc::logout();
        self.protected = true;
        self.epoch += 1;
        self.busy = false;
        self.locked = true;
        self.data = Snapshot::default();
        self.navigate(Home, w, cx);
        self.passwords[0].update(cx, |v, cx| v.focus(w, cx));
    }
    fn submit(&mut self, action: Action, w: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.locked != matches!(action, Action::Unlock) {
            return;
        }
        let values = std::array::from_fn(|i| self.passwords[i].read(cx).value().to_string());
        self.clear_passwords(w, cx);
        if self.locked {
            self.passwords[0].update(cx, |v, cx| v.focus(w, cx))
        }
        self.busy = true;
        self.notice.clear();
        cx.notify();
        let epoch = self.epoch;
        cx.spawn(async move |weak, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { password::apply(action, values) })
                .await;
            let _ = weak.update(cx, |s, cx| {
                if epoch != s.epoch {
                    return;
                }
                s.busy = false;
                match result {
                    Ok((enabled, session)) => {
                        s.epoch += 1;
                        s.protected = enabled;
                        s.legacy=enabled && session.is_none();
                        ipc::set_session(session);
                        s.locked = false;
                        s.notice = match action {
                            Action::Unlock if s.legacy => "Пароль 0.3.0 действует только в этом профиле. Установите общий пароль в настройках от администратора.",
                            Action::Unlock => "",
                            Action::Save => "Пароль сохранён",
                            Action::Remove => "Пароль отключён",
                        }
                        .into();
                        s.refresh(cx)
                    }
                    Err(e) => s.notice = e.to_string(),
                }
                cx.notify();
            });
        })
        .detach();
    }
    fn wait_qr(&self, flow: Value, cx: &mut Context<Self>) {
        let epoch = self.epoch;
        cx.spawn(async move |weak, cx| {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let _ = weak.update(cx, |s, cx| {
                if s.epoch == epoch
                    && s.editor
                        .as_ref()
                        .is_some_and(|e| e.qr.is_some() && e.draft["target"]["flow"] == flow)
                {
                    s.request(json!({"cmd":"telegram_qr_poll","flow":flow}), cx);
                }
            });
        })
        .detach();
    }
    fn request(&mut self, q: Value, cx: &mut Context<Self>) {
        if self.busy || self.locked {
            return;
        }
        let cmd = text(&q["cmd"]).to_owned();
        let sftp_probe = editor::SftpProbe::new(&q["storage"]["target"]);
        self.busy = true;
        self.notice.clear();
        self.confirm = None;
        let epoch = self.epoch;
        cx.notify();
        cx.spawn(async move|weak,cx|{
            let result=cx.background_executor().spawn(async move{ipc::call(q)}).await;
            let _=weak.update(cx,|s,cx|{
                if s.epoch!=epoch{return}
                s.busy=false;
                match result{
                    Err(e)=>{
                        if cmd=="telegram_qr_poll" {
                            if let Some(editor)=&mut s.editor{
                                editor.qr=None;
                                editor.draft["target"]["flow"]=Value::Null;
                            }
                        }
                        s.notice=e.to_string()
                    },
                    Ok(v)=>match cmd.as_str(){
                        "telegram_start"|"telegram_finish"|"telegram_qr_start"|"telegram_qr_poll"=>{
                            if let Some(editor)=&mut s.editor{
                                let t=&mut editor.draft["target"];
                                if t["type"]!="telegram"{return}
                                for k in ["api_hash","login_code","cloud_password"]{t[k]=json!("");}
                                if v["qr"].is_array() || v["waiting"]==true {
                                    if v["qr"].is_array() {
                                        editor.qr=Some(v["qr"].clone());
                                        t["flow"]=v["flow"].clone();
                                        editor.fields.clear();
                                    }
                                    let flow=t["flow"].clone();
                                    s.wait_qr(flow,cx);
                                    cx.notify();
                                    return;
                                }
                                editor.qr=None;
                                if cmd=="telegram_start" {
                                    t["flow"]=v["flow"].clone();
                                    s.notice="Введите код из Telegram и подтвердите вход.".into()
                                }else if v["two_factor"]==true{
                                    t["two_factor"]=json!(true);
                                    s.notice="Введите облачный пароль Telegram.".into()
                                }else{
                                    t["account"]=v["account"].clone();
                                    t["channel"]=v["channel"].clone();
                                    t["flow"]=Value::Null;
                                    t["two_factor"]=json!(false);
                                    s.notice=format!("Вход выполнен. ID канала: {}. Сохраните хранилище.",text(&v["channel"]));
                                }
                                editor.fields.clear();
                            }
                        }
                        "telegram_list"=>s.telegram=Some(v),
                        "telegram_download"=>s.notice=format!("Скачано: {}",text(&v["path"])),
                        "telegram_compat"=>s.notice=format!("Канал TeleDrive готов: {}",text(&v["channel"])),
                        "get_job"=>s.edit(Form::Job,v,cx),
                        "get_notify"=>s.edit(Form::Notify,v,cx),
                        "gdrive_auth_start"=>{
                            let url=text(&v["url"]);
                            if url.starts_with("https://accounts.google.com/"){
                                cx.open_url(url);
                                if let Some(editor)=&s.editor{
                                    let t=&editor.draft["target"];
                                    s.request(json!({"cmd":"gdrive_auth_finish","flow":v["flow"],"client_id":t["client_id"],"client_secret":t["client_secret"],"storage_id":editor.draft["id"]}),cx)
                                }
                            }else{s.notice="Неожиданный адрес входа Google".into()}
                        }
                        "gdrive_auth_finish"=>{
                            if let Some(editor)=&mut s.editor{
                                for k in ["refresh_token","email"]{editor.draft["target"][k]=v[k].clone();}
                                editor.fields.clear();
                                s.notice="Вход выполнен. Сохраните хранилище.".into()
                            }
                        }
                        "list_databases" => {
                            if let Some(editor) = &mut s.editor {
                                editor.databases = list(&v).iter().filter_map(Value::as_str).map(str::to_owned).collect();
                                if editor.databases.is_empty() {
                                    s.notice = "Сервер не вернул ни одной базы".into();
                                }
                            }
                        }
                        "test_storage" if sftp_probe.is_some() => {
                            let filled = s.editor.as_mut().zip(sftp_probe.as_ref()).is_some_and(
                                |(editor, probe)| editor.fill_sftp_key(probe, text(&v["host_key"]), cx)
                            );
                            s.notice = if filled {
                                "Подключение успешно. Отпечаток SSH заполнен. Сверьте его с ключом сервера и нажмите «Сохранить»."
                            } else {
                                "Подключение успешно. Отпечаток SSH не заполнен автоматически. Проверьте параметры и повторите проверку."
                            }.into();
                        }
                        "test_storage"|"list_vms"|"check_ssh_paths"|"telegram_chats"|"find1c"|"list_its_configurations"=>s.notice=v.to_string(),
                        "test_notify"=>s.notice="Сообщение отправлено".into(),
                        _=>{
                            if cmd.starts_with("save_"){s.editor=None}
                            s.notice=if v["queued"]==false{"Задание уже запущено или стоит в очереди"}else{"Готово"}.into();
                            s.refresh(cx)
                        }
                    }
                }
                cx.notify();
            });
        }).detach();
    }
    fn edit(&mut self, form: Form, value: Value, cx: &mut Context<Self>) {
        self.notice.clear();
        self.editor = Some(editor::Editor {
            advanced: form == Form::Job && value["id"].is_string() && value["id"] != NIL,
            step: Default::default(),
            databases: Vec::new(),
            qr: None,
            form,
            draft: form.edit(value),
            fields: Default::default(),
        });
        cx.notify();
    }
}

fn main() {
    Application::new()
        .with_assets(gpui_component_assets::Assets)
        .run(|cx| {
            gpui_component::init(cx);
            palette(cx);
            let tray = native::Tray::start();
            let hidden = tray.is_some() && std::env::args_os().any(|a| a == "--tray");
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(1170.), px(760.)),
                    cx,
                ))),
                window_min_size: Some(size(px(860.), px(550.))),
                focus: !hidden,
                ..Default::default()
            };
            if cx
                .open_window(options, move |w, cx| {
                    w.set_window_title("SteadyBackup");
                    let view = cx.new(|cx| {
                        cx.observe_window_appearance(w, |_, w, cx| {
                            gpui_component::Theme::sync_system_appearance(Some(w), cx);
                            palette(cx);
                            cx.notify()
                        })
                        .detach();
                        Client::new(w, cx)
                    });
                    let weak = view.downgrade();
                    if native::bind(w) && tray.is_some() {
                        if hidden {
                            native::hide()
                        }
                        w.on_window_should_close(cx, move |w, cx| {
                            let _keep = &tray;
                            if weak
                                .update(cx, |s, _| s.busy && (s.page == Password || s.locked))
                                .unwrap_or(false)
                            {
                                return false;
                            }
                            let _ = weak.update(cx, |s, cx| s.lock(w, cx));
                            native::hide();
                            false
                        })
                    } else {
                        w.on_window_should_close(cx, |_, cx| {
                            cx.quit();
                            true
                        })
                    }
                    cx.new(|cx| Root::new(view, w, cx))
                })
                .is_err()
            {
                cx.quit()
            }
        })
}

fn palette(cx: &mut App) {
    let theme = gpui_component::Theme::global_mut(cx);
    let dark = theme.is_dark();
    let color = |light, dark_color| Hsla::from(rgb(if dark { dark_color } else { light }));
    let t = &mut theme.colors;
    t.background = color(0xffffff, 0x18202d);
    t.foreground = color(0x162338, 0xeaf0fa);
    t.muted = color(0xf1f5fa, 0x101722);
    t.muted_foreground = color(0x526581, 0xa9bad2);
    t.primary = color(0x195ac6, 0x8dbdff);
    t.primary_foreground = color(0xffffff, 0x0d2243);
    t.primary_hover = color(0x164697, 0xafd0ff);
    t.secondary = color(0xeaf0f8, 0x253347);
    t.accent = color(0xdce9fe, 0x2b405f);
    t.border = color(0xdbe3ef, 0x344256);
    t.success = color(0x087654, 0x57dcb4);
    t.warning = color(0x955100, 0xffc269);
    t.danger = color(0xc02e44, 0xff8891);
}
