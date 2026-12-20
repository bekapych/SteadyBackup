use serde_json::{json, Value};

pub const NIL: &str = "00000000-0000-0000-0000-000000000000";
pub const SOURCES: &[&str] = &[
    "files",
    "one_c",
    "one_c_update",
    "one_c_download",
    "ms_sql",
    "postgresql",
    "firebird",
    "hyper_v",
    "mysql",
    "ssh_files",
];
pub const TARGETS: &[&str] = &["local", "smb", "sftp", "web_dav", "google_drive", "storage"];
pub const STORAGE_TYPES: &[&str] = &[
    "local",
    "smb",
    "sftp",
    "web_dav",
    "google_drive",
    "telegram",
];
pub const CONNECTIONS: &[&str] = &[
    "ms_sql",
    "postgresql",
    "one_c",
    "web_dav",
    "firebird",
    "ssh",
];
pub const SCHEDULES: &[&str] = &["manual", "once", "daily", "weekly", "monthly", "interval"];
pub fn text(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}
pub fn list(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Form {
    Job,
    Group,
    Storage,
    Connection,
    Notify,
    Work,
    Update,
}

pub fn template(area: &str, kind: &str) -> Value {
    let mut v = match (area, kind) {
        ("schedule", "once") => json!({"at":""}),
        ("schedule", "daily") => json!({"times":["02:00:00"]}),
        ("schedule", "weekly") => json!({"times":["02:00:00"],"days":["Mon"]}),
        ("schedule", "monthly") => json!({"times":["02:00:00"],"days":[1]}),
        ("schedule", "interval") => json!({"minutes":60,"from":null,"to":null}),
        ("source", "files") => {
            json!({"paths":[],"include":[],"exclude":[],"kind":"full","full_every":0,"vss":true,"insecure_tls":false,"date_filter":dates(),"connection":null,"user":null,"password":null})
        }
        ("source", "one_c") => {
            json!({"ib_path":"","server_base":false,"platform_exe":null,"mode":"dump_dt","unlock_code":null,"connection":null,"user":null,"password":null,
                "sessions":{"block":false,"terminate":false,"deny_scheduled":false,"wait_seconds":60}})
        }
        ("source", "one_c_update") => {
            json!({"ib_path":"","updates_dir":"","backup_dir":"","platform_exe":null,"unlock_code":null,"force":false,"server_side":false,"run_handlers":true,"cluster_user":null,"cluster_password":null,"connection":null,"user":null,"password":null})
        }
        ("source", "one_c_download") => {
            json!({"template_dir":"","platform_dir":"","unzip_files":false,"insecure_tls":false,"check_only":false,"proxy":null,"its_accounts":[],"platform":{"start_version":"","its_account":null},"releases":{"enabled":true,"count":2,"its_account":null,"projects":["Platform83","Platform85"],"distributions":["Технологическая платформа 1С:Предприятия (64-bit) для Windows","Технологическая платформа 1С:Предприятия для Windows","Тонкий клиент 1С:Предприятия для Windows"]},"configurations":[]})
        }
        ("source", "ms_sql") => {
            json!({"server":"","database":"","databases":[],"separate_archives":false,"kind":"full","backup_dir":"","verify":true,"connection":null,"user":null,"password":null})
        }
        ("source", "postgresql") => {
            json!({"host":null,"port":null,"databases":[],"pg_dump":null,"format":"custom","globals":false,"verify":true,"separate_archives":false,"connection":null,"user":null,"password":null})
        }
        ("source", "firebird") => {
            json!({"gbak":"","host":null,"databases":[],"names_from":null,"path_template":null,"verify":true,"connection":null,"user":null,"password":null})
        }
        ("source", "hyper_v") => {
            json!({"vm_name":"","kind":"full","full_every":0,"consistency":"application"})
        }
        ("source", "mysql") => {
            json!({"ssh":null,"connection":null,"db_host":null,"db_port":null,"db_user":"","db_password":null,"databases":[],"separate_archives":false})
        }
        ("source", "ssh_files") => {
            json!({"ssh":null,"connection":null,"paths":[],"include":[],"exclude":[],"date_filter":dates(),"kind":"full","full_every":0})
        }
        ("connection", "ms_sql") => json!({"server":"","user":null,"password":null}),
        ("connection", "postgresql") => {
            json!({"host":null,"port":null,"user":null,"password":null})
        }
        ("connection", "ssh") => optional("ssh"),
        ("connection", "web_dav") => json!({"insecure_tls":false,"user":null,"password":null}),
        ("connection", _) => json!({"user":null,"password":null}),
        ("target", "smb") => json!({"path":"","user":null,"password":null}),
        ("target", "local") => json!({"path":""}),
        ("target", "storage") => json!({"storage":"","folder":""}),
        ("target", "telegram") => {
            json!({"account":NIL,"folder":"","phone":"","api_id":0,"api_hash":"","channel":"","flow":null,"login_code":"","two_factor":false,"cloud_password":""})
        }
        ("target", "sftp") => {
            json!({"host":"","port":22,"user":"","password":null,"key_file":null,"key_passphrase":null,"host_key":null,"path":"","post_command":null})
        }
        ("target", "web_dav") => json!({"url":"","user":null,"password":null,"insecure_tls":false}),
        ("target", "google_drive") => {
            json!({"account":null,"folder":"","client_id":null,"client_secret":null,"refresh_token":null,"email":null})
        }
        _ => json!({}),
    };
    v["type"] = json!(kind);
    v
}
fn dates() -> Value {
    json!({"field":"modified","mode":"all","within_hours":24,"since":null})
}
pub fn optional(key: &str) -> Value {
    match key {
        "ssh" => {
            json!({"host":"","port":22,"user":"","password":null,"key_file":null,"key_passphrase":null,"host_key":null})
        }
        "proxy" => json!({"host":"","port":null,"username":null,"password":null}),
        "email" => {
            json!({"enabled":true,"when":"problems","server":"","port":465,"security":"tls","user":null,"password":null,"from":"","to":""})
        }
        "telegram" => json!({"enabled":true,"when":"problems","bot_token":"","chat_id":""}),
        "its_accounts" => json!({"name":null,"username":"","password":null}),
        "configurations" => {
            json!({"human_name":"","program_name":"","start_version":"","its_account":null})
        }
        "destinations" => template("target", "local"),
        _ => Value::Null,
    }
}

// Дополняем пропущенные serde-поля, сохраняя неизвестные поля новых версий службы.
fn fill(v: &mut Value, defaults: Value) {
    if let (Some(obj), Value::Object(map)) = (v.as_object_mut(), defaults) {
        for (k, d) in map {
            if let Some(old) = obj.get_mut(&k) {
                fill(old, d)
            } else {
                obj.insert(k, d);
            }
        }
    }
}
fn populate(v: &mut Value, area: &str) {
    let d = template(area, text(&v["type"]));
    fill(v, d);
}
impl Form {
    pub fn edit(self, mut v: Value) -> Value {
        if v.is_null() {
            v = json!({})
        }
        if let Some(map) = v.as_object_mut() {
            map.remove("used_by");
            map.remove("next_run");
        }
        match self {
            Self::Job | Self::Group => {
                fill(
                    &mut v,
                    json!({"name":"","id":NIL,"enabled":true,"schedule":{"type":"manual"},"run_missed":true,"restarts":0,"restart_delay_minutes":5,"attempts":0}),
                );
                if self == Self::Job {
                    if v.get("source").is_none() {
                        v["source"] = template("source", "files");
                        v["destinations"] = json!([optional("destinations")]);
                    }
                    populate(&mut v["source"], "source");
                    for k in ["proxy", "ssh"] {
                        if let Some(value) = v["source"].get_mut(k) {
                            fill(value, optional(k))
                        }
                    }
                    for k in ["its_accounts", "configurations"] {
                        if let Some(values) = v["source"].get_mut(k).and_then(Value::as_array_mut) {
                            for item in values {
                                fill(item, optional(k))
                            }
                        }
                    }
                    if let Some(dest) = v["destinations"].as_array_mut() {
                        for d in dest {
                            populate(d, "target")
                        }
                    }
                    fill(
                        &mut v,
                        json!({"group":null,"timeout_minutes":null,"archive":{"enabled":true,"mode":"single","level":5,"password":null,"encrypt_headers":true,"volume_size":null,"test_after":true},"retention":{"keep_full":0,"keep_days":0,"keep_sets":0}}),
                    );
                } else {
                    v["jobs"] =
                        Value::Array(list(&v["jobs"]).iter().map(|j| j["id"].clone()).collect());
                }
            }
            Self::Storage => {
                fill(
                    &mut v,
                    json!({"name":"","id":"","note":null,"target":{"type":"local"}}),
                );
                populate(&mut v["target"], "target");
            }
            Self::Connection => {
                fill(&mut v, json!({"name":"","id":"","type":"ms_sql"}));
                populate(&mut v, "connection");
            }
            Self::Notify => fill(
                &mut v,
                json!({"computer_name":null,"email":null,"telegram":null}),
            ),
            Self::Update => v = json!({"auto_install":v["auto_install"],"check":v["check"]}),
            Self::Work => v = json!({"work_dir":v["work_dir"]}),
        }
        v
    }

    pub fn save(self, mut v: Value) -> Value {
        match self {
            Self::Job => json!({"cmd":"save_job","job":v}),
            Self::Group => {
                let jobs = v["jobs"].take();
                json!({"cmd":"save_group","group":v,"jobs":jobs})
            }
            Self::Storage => {
                if v["target"]["type"] == "telegram" {
                    let t = &v["target"];
                    v["target"] =
                        json!({"type":"telegram","account":t["account"],"folder":t["folder"]});
                }
                json!({"cmd":"save_storage","storage":v})
            }
            Self::Connection => json!({"cmd":"save_connection","connection":v}),
            Self::Notify => json!({"cmd":"save_notify","settings":v}),
            Self::Update => json!({"cmd":"save_update_settings","settings":v}),
            Self::Work => json!({"cmd":"save_settings","work_dir":v["work_dir"]}),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn telegram_login_fields_are_never_saved() {
        let mut v = Form::Storage.edit(json!({"name":"TG","target":{"type":"telegram"}}));
        v["target"]["api_hash"] = json!("temporary");
        v["target"]["login_code"] = json!("temporary");
        v["target"]["flow"] = json!("temporary");
        let q = Form::Storage.save(v);
        assert_eq!(
            q["storage"]["target"],
            json!({"type":"telegram","account":NIL,"folder":""})
        );
        serde_json::from_value::<steady_core::resources::Storage>(q["storage"].clone()).unwrap();
    }
    #[test]
    fn templates_match_service() {
        for source in SOURCES {
            let mut j = Form::Job.edit(Value::Null);
            j["source"] = template("source", source);
            j["destinations"] =
                Value::Array(TARGETS.iter().map(|s| template("target", s)).collect());
            serde_json::from_value::<steady_core::Job>(j).unwrap();
        }
        for kind in CONNECTIONS {
            serde_json::from_value::<steady_core::resources::Connection>(
                Form::Connection.edit(template("connection", kind)),
            )
            .unwrap();
        }
        serde_json::from_value::<steady_core::notify::NotifySettings>(
            json!({"email":optional("email"),"telegram":optional("telegram")}),
        )
        .unwrap();
    }
    #[test]
    fn preserves_secrets_and_order() {
        let v =
            json!({"id":"a","name":"test","type":"web_dav","password":"dpapi:stored","extra":3});
        let q = Form::Connection.save(Form::Connection.edit(v));
        assert_eq!(q["connection"]["password"], "dpapi:stored");
        assert_eq!(q["connection"]["extra"], 3);
        let q = Form::Group.save(Form::Group.edit(json!({"jobs":[{"id":"b"},{"id":"a"}]})));
        assert_eq!(q["jobs"], json!(["b", "a"]));
    }
}
