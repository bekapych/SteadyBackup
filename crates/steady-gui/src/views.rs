use super::*;
use gpui_component::{Icon, IconName};

#[cfg(test)]
mod tests {
    use super::{json, Column, Page, Table};
    #[test]
    fn settings_pages_share_navigation() {
        for page in [
            Page::Groups,
            Page::Stores,
            Page::Connections,
            Page::Password,
            Page::Settings,
        ] {
            assert!(page.section() == Page::Settings);
        }
        assert!(Page::Jobs.section() == Page::Jobs);
    }

    #[test]
    fn sorting_filter_and_selection_follow_ids() {
        let jobs = [
            json!({"id":"b","name":"База Б","next_run":"2026-12-19T13:00:00"}),
            json!({"id":"c","name":"Архив"}),
            json!({"id":"a","name":"База А","next_run":"2026-12-19T11:00:00"}),
        ];
        let mut table = Table::default();
        assert_eq!(table.rows(&jobs, "база")[0]["id"], "a");
        table.selected = Some("b".into());
        table.sort(Column::Next);
        let rows = table.rows(&jobs, "");
        assert_eq!(rows[0]["id"], "a");
        assert_eq!(table.selection(&rows).unwrap()["id"], "b");
        table.sort(Column::Next);
        let rows = table.rows(&jobs, "");
        assert_eq!(rows[0]["id"], "b");
        assert_eq!(rows[2]["id"], "c");
        assert!(table.selection(&table.rows(&jobs, "архив")).is_none());
    }
}

pub fn button(
    cx: &Context<Client>,
    id: impl Into<SharedString>,
    title: impl Into<SharedString>,
    primary: bool,
    action: impl Fn(&mut Client, &mut Window, &mut Context<Client>) + 'static,
) -> Stateful<Div> {
    let t = cx.theme();
    let hover = if primary { t.primary_hover } else { t.accent };
    h_flex()
        .id(id.into())
        .px_3()
        .py_2()
        .rounded_md()
        .justify_center()
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .bg(if primary { t.primary } else { t.secondary })
        .text_color(if primary {
            t.primary_foreground
        } else {
            t.foreground
        })
        .hover(move |d| d.bg(hover))
        .cursor_pointer()
        .child(title.into())
        .on_click(cx.listener(move |s, _, w, cx| {
            if !s.busy {
                action(s, w, cx);
                cx.notify()
            }
        }))
}
pub fn panel(cx: &App) -> Div {
    v_flex()
        .p_4()
        .gap_3()
        .border_1()
        .border_color(cx.theme().border)
        .rounded_lg()
        .bg(cx.theme().background)
        .flex_shrink_0()
}
fn heading(s: impl Into<SharedString>) -> Div {
    div()
        .text_lg()
        .font_weight(FontWeight::SEMIBOLD)
        .child(s.into())
}
fn time(v: &Value) -> String {
    let s = text(v);
    if s.is_empty() {
        "—".into()
    } else {
        s.chars().take(16).collect::<String>().replace('T', " ")
    }
}
const PAGES: [(Page, &str, IconName); 4] = [
    (Home, "Обзор", IconName::LayoutDashboard),
    (Jobs, "Задания", IconName::Calendar),
    (History, "Журнал", IconName::BookOpen),
    (Settings, "Настройки", IconName::Settings),
];

const TABS: [(Page, &str); 5] = [
    (Settings, "Общие"),
    (Groups, "Группы"),
    (Stores, "Хранилища"),
    (Connections, "Подключения"),
    (Password, "Пароль входа"),
];

impl Page {
    fn section(self) -> Self {
        match self {
            Groups | Stores | Connections | Password => Settings,
            other => other,
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Column {
    #[default]
    Name,
    State,
    Schedule,
    Last,
    Next,
}

impl Column {
    fn width(self) -> Option<f32> {
        match self {
            Self::Name => None,
            Self::State => Some(147.),
            Self::Schedule => Some(145.),
            Self::Last | Self::Next => Some(134.),
        }
    }
    fn cell(self) -> Div {
        match self.width() {
            Some(width) => div().w(px(width)).flex_shrink_0(),
            None => div().flex_1().min_w_0(),
        }
    }
    fn value(self, job: &Value) -> &str {
        match self {
            Self::Name => text(&job["name"]),
            Self::State => state(job),
            Self::Schedule => label(text(&job["schedule"]["type"])),
            Self::Last => text(&job["last_run"]),
            Self::Next => text(&job["next_run"]),
        }
    }
}
fn state(job: &Value) -> &'static str {
    if job["running"] == true {
        return "Выполняется";
    }
    if job["queued"] == true {
        return "В очереди";
    }
    if job["enabled"] == false {
        return "Отключено";
    }
    match text(&job["last_status"]) {
        "ok" => "Успешно",
        "warning" => "Предупреждение",
        "error" => "Ошибка",
        _ => "Нет запусков",
    }
}

#[derive(Default)]
pub(super) struct Table {
    column: Column,
    descending: bool,
    pub(super) selected: Option<String>,
}

impl Table {
    fn sort(&mut self, column: Column) {
        self.descending = if column == self.column {
            !self.descending
        } else {
            column == Column::Last
        };
        self.column = column;
    }
    fn rows<'a>(&self, jobs: &'a [Value], search: &str) -> Vec<&'a Value> {
        let query = search.trim().to_lowercase();
        let mut rows: Vec<_> = jobs
            .iter()
            .filter(|j| text(&j["name"]).to_lowercase().contains(&query))
            .collect();
        rows.sort_by_cached_key(|job| self.column.value(job).to_lowercase());
        if self.descending {
            rows.reverse()
        }
        // У заданий без запуска нет даты: держим их внизу при обоих направлениях.
        if matches!(self.column, Column::Last | Column::Next) {
            rows.sort_by_key(|job| self.column.value(job).is_empty())
        }
        rows
    }
    fn selection<'a>(&self, rows: &[&'a Value]) -> Option<&'a Value> {
        let id = self.selected.as_deref()?;
        rows.iter().copied().find(|job| job["id"] == id)
    }
}

impl Client {
    fn jobs_table(&self, wide: bool, cx: &Context<Self>) -> Div {
        let t = cx.theme();
        let jobs = list(&self.data.jobs);
        let rows = self.table.rows(jobs, &self.search.read(cx).value());
        let selected = self.table.selection(&rows);
        let mut head = h_flex()
            .flex_shrink_0()
            .gap_2()
            .px_3()
            .py_3()
            .bg(t.secondary)
            .text_sm()
            .font_weight(FontWeight::SEMIBOLD);
        for (col, name) in [
            (Column::Name, "Задание"),
            (Column::State, "Статус"),
            (Column::Schedule, "Расписание"),
            (Column::Last, "Последний"),
            (Column::Next, "Следующий"),
        ] {
            if col == Column::Schedule && !wide {
                continue;
            }
            let active = self.table.column == col;
            let primary = t.primary;
            head = head.child(
                col.cell()
                    .id(name)
                    .cursor_pointer()
                    .hover(move |d| d.text_color(primary))
                    .when(active, |d| d.text_color(primary))
                    .child(if active {
                        format!("{name}  {}", if self.table.descending { "↓" } else { "↑" })
                    } else {
                        name.to_owned()
                    })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.table.sort(col);
                        cx.notify()
                    })),
            );
        }
        let mut body = div().id("job-rows").flex_1().min_h_0().overflow_y_scroll();
        if rows.is_empty() {
            let message = if !self.offline.is_empty() {
                "Ожидание подключения к службе"
            } else if jobs.is_empty() {
                "Заданий пока нет"
            } else {
                "По этому запросу ничего не найдено"
            };
            body = body.child(
                div()
                    .p_6()
                    .text_center()
                    .text_color(t.muted_foreground)
                    .child(message),
            );
        }
        for job in &rows {
            let id = text(&job["id"]).to_owned();
            let name = text(&job["name"]).to_owned();
            let active = self.table.selected.as_ref() == Some(&id);
            let status = state(job);
            let color = match status {
                "Успешно" => t.success,
                "Предупреждение" => t.warning,
                "Ошибка" => t.danger,
                "Выполняется" | "В очереди" => t.primary,
                _ => t.muted_foreground,
            };
            let mut source = label(text(&job["source"])).to_owned();
            if !job["group"].is_null() {
                if let Some(g) = list(&self.data.groups)
                    .iter()
                    .find(|g| g["id"] == job["group"])
                {
                    source.push_str(" · ");
                    source.push_str(text(&g["name"]));
                }
            }
            let hover = t.secondary;
            let row = h_flex()
                .id(SharedString::from(id.clone()))
                .gap_2()
                .px_3()
                .py_2()
                .border_b_1()
                .border_color(t.border)
                .text_sm()
                .cursor_pointer()
                .when(active, |d| d.bg(t.accent))
                .when(!active, |d| d.hover(move |d| d.bg(hover)))
                .child(
                    Column::Name
                        .cell()
                        .child(
                            div()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(name),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(t.muted_foreground)
                                .child(source),
                        ),
                )
                .child(
                    Column::State
                        .cell()
                        .text_color(color)
                        .child(format!("●  {status}")),
                )
                .when(wide, |d| {
                    d.child(
                        Column::Schedule
                            .cell()
                            .truncate()
                            .child(Column::Schedule.value(job).to_owned()),
                    )
                })
                .child(Column::Last.cell().child(time(&job["last_run"])))
                .child(Column::Next.cell().child(time(&job["next_run"])))
                .on_click(cx.listener(move |s, _, _, cx| {
                    if !s.busy {
                        s.table.selected = if active { None } else { Some(id.clone()) };
                        cx.notify()
                    }
                }));
            body = body.child(row);
        }
        let mut footer = v_flex()
            .gap_2()
            .p_3()
            .flex_shrink_0()
            .border_t_1()
            .border_color(t.border)
            .text_sm();
        if let Some(job) = selected {
            let name = text(&job["name"]);
            let id = &job["id"];
            let mut details = v_flex()
                .gap_1()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(name.to_owned()),
                )
                .child(format!(
                    "{}  ·  {}  ·  Назначений: {}",
                    label(text(&job["source"])),
                    Column::Schedule.value(job),
                    job["destinations"]
                ));
            if let Some(error) = job["last_error"].as_str().filter(|s| !s.is_empty()) {
                details = details.child(
                    div()
                        .text_color(if job["last_status"] == "warning" {
                            t.warning
                        } else {
                            t.danger
                        })
                        .child(format!("Последний запуск: {error}")),
                );
            }
            footer = footer.child(
                div()
                    .id("job-details")
                    .max_h(px(88.))
                    .overflow_y_scroll()
                    .child(details),
            );
            if self.admin() {
                let active = job["running"] == true || job["queued"] == true;
                let run = if active {
                    self.command(
                        cx,
                        "Остановить",
                        json!({"cmd":"cancel_job","job_id":id}),
                        Some(format!("Остановить «{name}»?")),
                    )
                } else {
                    let query = json!({"cmd":"run_job","job_id":id});
                    button(cx, "run", "Запустить", true, move |s, _, c| {
                        s.request(query.clone(), c)
                    })
                };
                footer = footer.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(run)
                        .child(self.command(
                            cx,
                            "Изменить",
                            json!({"cmd":"get_job","job_id":id}),
                            None,
                        ))
                        .child(self.command(
                            cx,
                            "Копировать",
                            json!({"cmd":"copy_job","job_id":id}),
                            Some(format!("Создать копию «{name}» с тем же расписанием?")),
                        ))
                        .child(div().flex_1())
                        .child(
                            self.command(
                                cx,
                                "Удалить",
                                json!({"cmd":"delete_job","job_id":id}),
                                Some(format!("Удалить «{name}»?")),
                            )
                            .text_color(t.danger),
                        ),
                );
            }
        } else {
            footer = footer.text_color(t.muted_foreground).child(format!(
                "Показано: {} из {}{}",
                rows.len(),
                jobs.len(),
                if rows.is_empty() {
                    ""
                } else {
                    "   ·   Выберите строку для подробностей"
                }
            ));
        }
        v_flex()
            .flex_1()
            .min_h_0()
            .rounded_lg()
            .overflow_hidden()
            .bg(t.background)
            .border_1()
            .border_color(t.border)
            .child(head)
            .child(body)
            .child(footer)
    }
    fn password_panel(&self, cx: &Context<Self>) -> Div {
        let mut box_ = panel(cx).w(px(416.)).p_8().gap_4();
        if self.locked {
            box_ = box_.child(heading("SteadyBackup")).child(if self.legacy {
                "Введите прежний пароль профиля Windows"
            } else {
                "Введите пароль для входа"
            })
        } else {
            box_=box_.child(heading(if self.protected && !self.legacy{"Изменить пароль"}else{"Установить общий пароль"}))
                .child(div().text_sm().text_color(cx.theme().muted_foreground).child("Общий пароль интерфейса и IPC для всех пользователей компьютера, включая RDP. Расписание работает без входа."))
        }
        if !self.locked && !self.admin() {
            return box_.child("Изменить пароль может только администратор.");
        }
        if self.protected {
            box_ = box_.child(Input::new(&self.passwords[0]))
        }
        if self.locked {
            box_ = box_
                .child(button(cx, "unlock", "Войти", true, |s, w, c| {
                    s.submit(Action::Unlock, w, c)
                }))
                .child(button(cx, "exit", "Выход", false, |_, _, cx| {
                    cx.quit()
                }));
        } else {
            box_ = box_
                .child("Минимум 8 символов")
                .child(Input::new(&self.passwords[1]))
                .child(Input::new(&self.passwords[2]))
                .child(button(
                    cx,
                    "set",
                    "Сохранить пароль",
                    true,
                    |s, w, c| s.submit(Action::Save, w, c),
                ));
            if self.protected && !self.legacy {
                box_ = box_.child(button(
                    cx,
                    "off",
                    "Отключить по текущему паролю",
                    false,
                    |s, w, c| s.submit(Action::Remove, w, c),
                ))
            }
        }
        if self.locked {
            box_ = box_.child(self.message(cx))
        }
        box_
    }

    fn message(&self, cx: &Context<Self>) -> Div {
        let mut row = h_flex().gap_2().flex_shrink_0();
        if self.busy && !self.editor.as_ref().is_some_and(|e| e.qr.is_some()) {
            return row.child("Выполняется…");
        }
        if !self.notice.is_empty() {
            row = row
                .bg(cx.theme().secondary)
                .p_2()
                .rounded_md()
                .child(
                    div()
                        .id("notice")
                        .flex_1()
                        .max_h(px(150.))
                        .overflow_y_scroll()
                        .child(self.notice.clone()),
                )
                .child(button(cx, "dismiss", "×", false, |s, _, _| {
                    s.notice.clear()
                }))
        }
        row
    }

    fn dashboard(&self, cx: &Context<Self>) -> Div {
        let t = cx.theme();
        let jobs = list(&self.data.jobs);
        let mut cards = h_flex().gap_3();
        for (name, count, color) in [
            ("Всего заданий", jobs.len(), t.foreground),
            (
                "Успешно",
                jobs.iter().filter(|j| j["last_status"] == "ok").count(),
                t.success,
            ),
            (
                "Предупреждения",
                jobs.iter()
                    .filter(|j| j["last_status"] == "warning")
                    .count(),
                t.warning,
            ),
            (
                "Ошибки",
                jobs.iter().filter(|j| j["last_status"] == "error").count(),
                t.danger,
            ),
        ] {
            cards = cards.child(
                panel(cx)
                    .flex_1()
                    .child(div().text_sm().text_color(t.muted_foreground).child(name))
                    .child(
                        div()
                            .text_3xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(color)
                            .child(count.to_string()),
                    ),
            )
        }
        let r = &self.data.status["running"];
        let mut active = panel(cx).child(heading(format!(
            "Сейчас в очереди: {}",
            list(&self.data.status["queue"]).len()
        )));
        if !r.is_null() {
            active = active.child(format!("{}   ·   {}", text(&r["job"]), text(&r["phase"])));
        } else {
            active = active.child(if self.offline.is_empty() {
                "Нет активных заданий"
            } else {
                "Данные недоступны"
            })
        }
        v_flex()
            .gap_4()
            .child(cards)
            .child(active)
            .child(heading("Последние запуски"))
            .child(self.history(cx, 6))
    }
    fn history(&self, cx: &Context<Self>, limit: usize) -> Div {
        let mut rows = v_flex().gap_2();
        let search = self.search.read(cx).value().to_lowercase();
        let items = list(&self.data.history);
        if items.is_empty() {
            return rows.child("Записей пока нет");
        }
        for entry in items
            .iter()
            .rev()
            .filter(|v| text(&v["job"]).to_lowercase().contains(&search))
            .take(limit)
        {
            let (title, color) = if entry["ok"] != true {
                ("Ошибка", cx.theme().danger)
            } else if !list(&entry["warnings"]).is_empty() {
                ("Внимание", cx.theme().warning)
            } else {
                ("Успешно", cx.theme().success)
            };
            let mut item = panel(cx).child(
                h_flex()
                    .gap_3()
                    .child(div().flex_1().child(text(&entry["job"]).to_owned()))
                    .child(time(&entry["finished"]))
                    .child(div().w(px(110.)).text_color(color).child(title)),
            );
            for msg in list(&entry["warnings"])
                .iter()
                .chain([&entry["error"]])
                .filter_map(Value::as_str)
            {
                item = item.child(div().text_sm().text_color(color).child(msg.to_owned()))
            }
            if self.page == History {
                let report = &entry["report"];
                item = item.child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(format!("Начало: {}", time(&entry["started"]))),
                );
                if !report.is_null() {
                    item = item.child(format!(
                        "{}  ·  {} объектов  ·  {:.1} МиБ  ·  Назначений: {}",
                        text(&report["set_name"]),
                        report["items"],
                        report["bytes"].as_u64().unwrap_or_default() as f64 / 1048576.,
                        report["destinations_ok"]
                    ));
                    for msg in list(&report["errors"]).iter().filter_map(Value::as_str) {
                        item = item.child(msg.to_owned())
                    }
                }
            }
            rows = rows.child(item)
        }
        rows
    }
    fn command(
        &self,
        cx: &Context<Self>,
        name: &'static str,
        q: Value,
        confirm: Option<String>,
    ) -> Stateful<Div> {
        let id = format!(
            "{name}-{}",
            q.get("job_id")
                .or_else(|| q.get("batch"))
                .or_else(|| q.get("group_id"))
                .unwrap_or(&q["id"])
        );
        button(cx, id, name, false, move |s, _, cx| {
            if let Some(msg) = &confirm {
                s.confirm = Some((msg.clone(), q.clone()))
            } else {
                s.request(q.clone(), cx)
            }
        })
    }
    fn records(&self, cx: &Context<Self>, form: Form, values: &Value) -> Div {
        let mut rows = v_flex().gap_3();
        let search = self.search.read(cx).value().to_lowercase();
        let mut count = 0;
        for v in list(values)
            .iter()
            .filter(|v| text(&v["name"]).to_lowercase().contains(&search))
        {
            count += 1;
            let id = &v["id"];
            let name = text(&v["name"]);
            let summary = match form {
                Form::Group => format!(
                    "{} заданий  ·  Следующий: {}",
                    list(&v["jobs"]).len(),
                    time(&v["next_run"])
                ),
                _ => format!(
                    "{}  ·  {}  ·  Заданий: {}",
                    label(text(if form == Form::Storage {
                        &v["target"]["type"]
                    } else {
                        &v["type"]
                    })),
                    text(id),
                    list(&v["used_by"]).len()
                ),
            };
            let mut item = panel(cx).child(heading(name.to_owned())).child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(summary),
            );
            if v["enabled"] == false {
                item = item.child("Отключено")
            }
            if self.admin() {
                let mut actions = h_flex().gap_2().flex_wrap();
                let del = match form {
                    Form::Group => {
                        actions = actions.child(self.command(
                            cx,
                            "Запустить",
                            json!({"cmd":"run_group","group_id":id}),
                            None,
                        ));
                        json!({"cmd":"delete_group","group_id":id})
                    }
                    Form::Storage => {
                        if v["target"]["type"] == "telegram" {
                            actions = actions.child(self.command(
                                cx,
                                "Копии",
                                json!({"cmd":"telegram_list","id":id}),
                                None,
                            ));
                            actions = actions.child(self.command(
                                cx,
                                "TeleDrive",
                                json!({"cmd":"telegram_compat","id":id}),
                                Some("Сделать канал видимым в TeleDrive? Служба переименует собственный канал в TeleDrive Storage и проиндексирует существующие копии, сохранив чужие файлы.".into()),
                            ));
                        }
                        actions = actions.child(self.command(
                            cx,
                            "Проверить",
                            json!({"cmd":"test_storage","id":id}),
                            None,
                        ));
                        json!({"cmd":"delete_storage","id":id})
                    }
                    _ => json!({"cmd":"delete_connection","id":id}),
                };
                let value = v.clone();
                actions = actions.child(button(
                    cx,
                    format!("edit-{id}"),
                    "Изменить",
                    false,
                    move |s, _, c| s.edit(form, value.clone(), c),
                ));
                item = item.child(actions.child(self.command(
                    cx,
                    "Удалить",
                    del,
                    Some(format!("Удалить «{name}»?")),
                )));
            }
            rows = rows.child(item);
        }
        if count == 0 {
            rows = rows.child(if !search.is_empty() {
                "По этому запросу ничего не найдено"
            } else {
                match form {
                    Form::Group => "Групп пока нет",
                    Form::Storage => "Хранилищ пока нет",
                    _ => "Подключений пока нет",
                }
            })
        }
        rows
    }
    fn settings_tabs(&self, cx: &Context<Self>) -> Div {
        let t = cx.theme();
        let mut tabs = h_flex()
            .flex_shrink_0()
            .flex_wrap()
            .gap_1()
            .bg(t.background)
            .p_1()
            .rounded_lg()
            .border_1()
            .border_color(t.border);
        for (page, name) in TABS {
            let active = self.page == page;
            let hover = t.secondary;
            tabs = tabs.child(
                h_flex()
                    .id(name)
                    .justify_center()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .text_sm()
                    .font_weight(FontWeight::MEDIUM)
                    .when(active, |d| d.bg(t.accent).text_color(t.primary))
                    .when(!active, |d| d.cursor_pointer().hover(move |d| d.bg(hover)))
                    .child(name)
                    .on_click(cx.listener(move |s, _, w, c| {
                        if !s.busy && !active {
                            s.navigate(page, w, c)
                        }
                    })),
            );
        }
        tabs
    }
    fn settings(&self, cx: &Context<Self>) -> Div {
        let update = &self.data.update;
        let block = |icon: IconName, title: &'static str, summary: String| {
            panel(cx)
                .child(
                    h_flex()
                        .gap_3()
                        .text_color(cx.theme().primary)
                        .child(Icon::new(icon))
                        .child(heading(title).text_color(cx.theme().foreground)),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(cx.theme().muted_foreground)
                        .child(summary),
                )
        };
        let mut work = block(
            IconName::Folder,
            "Рабочая папка службы",
            text(&self.data.work["effective"]).to_owned(),
        );
        let mut summary = format!("Установленная версия: {}", text(&update["current"]));
        if let Some(latest) = update["latest"]["version"].as_str() {
            summary.push_str(&format!("   ·   Последняя версия: {latest}"))
        }
        let mut version = block(IconName::ArrowUp, "Обновления", summary);
        if let Some(error) = update["error"].as_str() {
            version = version.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().danger)
                    .child(error.to_owned()),
            )
        }
        if self.admin() {
            work = work.child(h_flex().gap_2().child(button(
                cx,
                "work",
                "Изменить папку",
                false,
                |s, _, c| s.edit(Form::Work, s.data.work.clone(), c),
            )));
            let mut actions = h_flex()
                .flex_wrap()
                .gap_2()
                .child(self.command(
                    cx,
                    "Проверить обновления",
                    json!({"cmd":"check_update"}),
                    None,
                ))
                .child(button(
                    cx,
                    "updates",
                    "Настроить",
                    false,
                    |s, _, c| s.edit(Form::Update, s.data.update.clone(), c),
                ));
            if update["available"] == true && update["can_install"] == true {
                actions = actions.child(self.command(
                    cx,
                    "Установить",
                    json!({"cmd":"install_update"}),
                    Some("Установить обновление и перезапустить службу?".into()),
                ))
            }
            version = version.child(actions)
        }
        let mut rows = v_flex().gap_3().child(work);
        if self.admin() {
            rows = rows.child(
                block(
                    IconName::Bell,
                    "Уведомления",
                    "Отчёты о выполнении заданий по электронной почте и в Telegram.".into(),
                )
                .child(h_flex().child(self.command(
                    cx,
                    "Настроить уведомления",
                    json!({"cmd":"get_notify"}),
                    None,
                ))),
            );
        }
        rows = rows.child(version);
        if self.admin() {
            rows=rows.child(block(IconName::Copy,"Импорт и экспорт","Копия .sbk привязана к этому профилю Windows. Для импорта подходят и старые файлы JSON.".into())
                .child(h_flex().gap_2().flex_wrap()
                    .child(button(cx,"export","Экспорт",false,|s,_,c|s.transfer(true,false,c)))
                    .child(button(cx,"import","Импорт",false,|s,_,c|s.transfer(false,false,c)))
                    .child(button(cx,"replace","Импорт с заменой",false,|s,_,c|s.transfer(false,true,c)))))
        }
        rows
    }
}

impl Render for Client {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.theme();
        let mut root = h_flex()
            .size_full()
            .font_family("Segoe UI")
            .text_color(t.foreground)
            .bg(t.muted);
        if self.locked {
            return root
                .items_center()
                .justify_center()
                .child(self.password_panel(cx));
        }
        let mut nav = v_flex()
            .w(px(205.))
            .h_full()
            .bg(t.background)
            .p_3()
            .gap_1()
            .border_r_1()
            .border_color(t.border)
            .child(
                div()
                    .p_3()
                    .mb_3()
                    .text_xl()
                    .font_weight(FontWeight::BOLD)
                    .text_color(t.primary)
                    .child("SteadyBackup"),
            );
        let mut title = "";
        for (page, name, icon) in PAGES {
            let active = self.page.section() == page;
            if active {
                title = name
            }
            let hover = t.accent;
            nav = nav.child(
                h_flex()
                    .id(name)
                    .p_3()
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .when(active, |d| {
                        d.bg(t.accent)
                            .text_color(t.primary)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .hover(move |d| d.bg(hover))
                    .child(Icon::new(icon))
                    .child(name)
                    .on_click(cx.listener(move |s, _, w, c| {
                        if !s.busy && s.editor.is_none() {
                            s.navigate(page, w, c)
                        }
                    })),
            )
        }
        nav = nav.child(div().flex_1());
        if self.protected {
            nav = nav.child(button(
                cx,
                "lock",
                "Заблокировать",
                false,
                |s, w, c| s.lock(w, c),
            ))
        }
        nav = nav
            .child(button(cx, "quit", "Выход", false, |_, _, cx| {
                cx.quit()
            }))
            .child(
                div()
                    .text_xs()
                    .p_2()
                    .text_color(t.muted_foreground)
                    .child(format!("Версия {}", env!("CARGO_PKG_VERSION"))),
            );
        root = root.child(nav);
        if let Some(editor) = self.editor.as_ref().filter(|e| e.form == Form::Job) {
            title = if editor.draft["id"] == NIL {
                "Новое задание"
            } else {
                "Редактирование задания"
            };
        }
        let mut head = h_flex().gap_3().child(
            div()
                .flex_1()
                .text_2xl()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        );
        if self.offline.is_empty() {
            head = head.child(
                div()
                    .text_sm()
                    .text_color(t.success)
                    .child(if self.admin() {
                        "●  Служба работает"
                    } else {
                        "●  Только просмотр"
                    }),
            );
            if !self.admin() {
                head = head.child(button(
                    cx,
                    "admin",
                    "Администратор",
                    false,
                    |s, _, _| {
                        if !native::elevate() {
                            s.notice = "Повышение прав отменено".into()
                        }
                    },
                ))
            }
        } else {
            head = head.child(
                div()
                    .text_sm()
                    .text_color(t.danger)
                    .child(self.offline.clone()),
            )
        }
        head = head.child(button(
            cx,
            "refresh",
            "Обновить",
            false,
            |s, _, c| s.refresh(c),
        ));
        let mut body = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_6()
            .gap_3()
            .child(head)
            .child(self.message(cx));
        if let Some((msg, q)) = &self.confirm {
            body = body.child(
                panel(cx).child(msg.clone()).child(
                    h_flex()
                        .gap_2()
                        .child(self.command(cx, "Подтвердить", q.clone(), None))
                        .child(button(cx, "cancel", "Отмена", false, |s, _, _| {
                            s.confirm = None
                        })),
                ),
            );
            return root.child(body);
        }
        if self.editor.is_some() {
            return root.child(body.child(self.render_editor(w, cx)));
        }
        if let Some(catalog) = &self.telegram {
            let items = list(&catalog["items"]);
            let mut rows = v_flex().gap_3().child(heading(format!(
                "Telegram · Записей: {}",
                items.len()
            )));
            for entry in items {
                if entry.get("file").is_some() {
                    let mut title = format!(
                        "{} / {} · Частей: {} · {} байт",
                        text(&entry["folder"]),
                        text(&entry["name"]),
                        entry["count"],
                        entry["bytes"]
                    );
                    if entry["encrypted"] == true {
                        title.push_str(" · зашифрован TeleDrive");
                    }
                    let mut row = panel(cx).child(title);
                    if entry["encrypted"] == true {
                        row = row.child("Расшифровка TDE1 в SteadyBackup не поддерживается");
                    } else {
                        row = row.child(self.command(
                            cx,
                            "Скачать файл",
                            json!({"cmd":"telegram_download","id":catalog["id"],"file":entry["file"]}),
                            Some("Скачать файл из канала и проверить SHA-256, если он указан?".into()),
                        ));
                    }
                    rows = rows.child(row);
                } else {
                    rows = rows.child(
                        panel(cx)
                            .child(format!(
                                "{} / {} · Томов: {} · {} байт",
                                text(&entry["folder"]),
                                text(&entry["name"]),
                                entry["count"],
                                entry["bytes"]
                            ))
                            .child(self.command(
                                cx,
                                "Скачать набор",
                                json!({"cmd":"telegram_download","id":catalog["id"],"batch":entry["batch"]}),
                                Some("Скачать все тома в папку downloads службы и проверить SHA-256?".into()),
                            )),
                    );
                }
            }
            return root.child(
                body.child(button(
                    cx,
                    "tg-back",
                    "К хранилищам",
                    false,
                    |s, _, _| s.telegram = None,
                ))
                .child(
                    div()
                        .id("tg-backups")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(rows),
                ),
            );
        }
        if self.page.section() == Settings {
            body = body.child(self.settings_tabs(cx));
            let hint=match self.page{
                Groups=>"Объедините задания, чтобы запускать их в заданном порядке по общему расписанию.",
                Stores=>"Задайте место для копий один раз и выбирайте его в разных заданиях.",
                Connections=>"Сохраните параметры доступа к серверам и базам для повторного использования.",
                _=>""
            };
            if !hint.is_empty() {
                body = body.child(div().text_sm().text_color(t.muted_foreground).child(hint))
            }
        }
        let collection = match self.page {
            Jobs => Some((Form::Job, &self.data.jobs)),
            Groups => Some((Form::Group, &self.data.groups)),
            Stores => Some((Form::Storage, &self.data.stores)),
            Connections => Some((Form::Connection, &self.data.connections)),
            _ => None,
        };
        if collection.is_some() || self.page == History {
            let mut tools = h_flex()
                .gap_3()
                .child(div().flex_1().child(Input::new(&self.search)));
            if self.admin() {
                if let Some((form, _)) = collection {
                    tools = tools.child(button(
                        cx,
                        "add",
                        match form {
                            Form::Job => "+  Создать задание",
                            Form::Group => "+  Создать группу",
                            Form::Storage => "+  Добавить хранилище",
                            _ => "+  Добавить подключение",
                        },
                        true,
                        move |s, _, c| s.edit(form, Value::Null, c),
                    ))
                } else {
                    tools = tools.child(self.command(
                        cx,
                        "Очистить журнал",
                        json!({"cmd":"clear_history"}),
                        Some("Удалить все записи журнала?".into()),
                    ))
                }
            }
            body = body.child(tools)
        }
        if self.page == Jobs {
            return root
                .child(body.child(self.jobs_table(w.viewport_size().width >= px(1050.), cx)));
        }
        let content = if let Some((form, items)) = collection {
            self.records(cx, form, items)
        } else {
            match self.page {
                Home => self.dashboard(cx),
                History => self.history(cx, 200),
                Settings => self.settings(cx),
                _ => self.password_panel(cx),
            }
        };
        root.child(
            body.child(
                div()
                    .id(TABS
                        .iter()
                        .find(|(page, _)| *page == self.page)
                        .map_or(title, |(_, name)| *name))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(content),
            ),
        )
    }
}
