//! Выгрузка 1С через DESIGNER или копия файла 1Cv8.1CD.

use super::onec_update::{
    ensure_unlock_code,
    platform::{resolve_platform, Platform, Target},
    sessions::{self, ComLock, RacBase},
};
use super::{dir_size, Prepared};
use crate::job::{BackupKind, OneCMode, OneCSessions};
use anyhow::{bail, Context, Result};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub struct OneCParams<'a> {
    pub server_base: bool,
    pub sessions: &'a OneCSessions,
    pub ib_path: &'a str,
    pub platform_exe: Option<&'a str>,
    pub user: Option<&'a str>,
    pub password: Option<&'a str>,
    pub mode: OneCMode,
    pub unlock_code: Option<&'a str>,
    pub timeout: std::time::Duration,
}

pub fn prepare(p: &OneCParams, staging: &Path) -> Result<Prepared> {
    p.sessions.validate(p.mode, p.server_base)?;
    let target = if p.server_base {
        let (server, name) = p
            .ib_path
            .trim()
            .split_once('\\')
            .context(r"укажите сервер\имя базы")?;
        if server.contains(['/', ',', ';', '"', ' '])
            || server.starts_with('-')
            || name.contains(['\\', '/', ';', '"'])
            || name.trim() != name
        {
            bail!(r"ожидается один сервер и одна база: сервер\имя");
        }
        Target::Server {
            server: server.into(),
            name: name.into(),
        }
    } else {
        Target::File(PathBuf::from(p.ib_path))
    };
    target.validate()?;
    std::fs::create_dir_all(staging)?;
    match p.mode {
        OneCMode::DumpDt => dump_dt(p, target, staging)?,
        OneCMode::CopyFile => {
            let cd = Path::new(p.ib_path).join("1Cv8.1CD");
            std::fs::copy(&cd, staging.join("1Cv8.1CD"))
                .context("копирование 1Cv8.1CD (база открыта? используйте выгрузку .dt или VSS)")?;
        }
    }
    let (items, bytes) = dir_size(staging);
    Ok(Prepared {
        kind: BackupKind::Full,
        new_state: None,
        items,
        bytes,
        warnings: vec![],
        packed: false,
        parts: vec![],
        failures: vec![],
    })
}

impl OneCSessions {
    pub fn enabled(&self) -> bool {
        self.block || self.terminate || self.deny_scheduled
    }
    pub fn validate(&self, mode: OneCMode, server: bool) -> Result<()> {
        if mode == OneCMode::CopyFile && (server || self.enabled()) {
            bail!("копирование .1CD доступно только для файловой базы без управления сеансами");
        }
        if self.enabled() && !self.block {
            bail!("для управления сеансами включите блокировку входа")
        }
        if self.deny_scheduled && !server {
            bail!("запрет регламентных заданий доступен только для серверной базы")
        }
        Ok(())
    }
}

fn with_restore(
    operation: impl FnOnce() -> Result<()>,
    restore: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(operation))
        .unwrap_or_else(|_| Err(anyhow::anyhow!("1С: аварийное завершение операции")));
    // У отменённого задания процесс восстановления должен запуститься с собственным флагом.
    let _guard = crate::process::enter_cancel(crate::process::CancelFlag::new());
    if let Err(e) = restore() {
        let reason = result
            .err()
            .map(|err| format!("{err:#}; "))
            .unwrap_or_default();
        bail!("{reason}1С: не удалось восстановить доступ, проверьте блокировки вручную: {e:#}");
    }
    result
}

fn wait_empty(seconds: u32, mut count: impl FnMut() -> Result<usize>) -> Result<()> {
    let start = Instant::now();
    loop {
        crate::process::check_cancel()?;
        let n = count()?;
        if n == 0 {
            return Ok(());
        }
        let left = Duration::from_secs(seconds.into()).saturating_sub(start.elapsed());
        if left.is_zero() {
            bail!("1С: в базе остались сеансы ({n}), выгрузка отменена. Для файловой базы проверьте также удалённые подключения")
        }
        crate::util::sleep_cancellable(left.min(Duration::from_secs(2)));
    }
}

fn dump_dt(p: &OneCParams, target: Target, staging: &Path) -> Result<()> {
    let dt = staging.join(format!("{}.dt", target.short_name()));
    let mut platform = Platform {
        exe: resolve_platform(p.platform_exe)?,
        target,
        user: p.user.unwrap_or_default().into(),
        password: p.password.unwrap_or_default().into(),
        uc: p.unlock_code.unwrap_or_default().into(),
        timeout: p.timeout,
        // Сценарии, состояние блокировки и журнал не должны попадать в архив.
        work: staging
            .parent()
            .context("нет рабочего каталога")?
            .join(format!("onec-{}", uuid::Uuid::new_v4())),
    };
    let dump = |platform: &Platform| {
        crate::process::check_cancel()?;
        tracing::info!("1С: выгрузка {} в .dt", platform.target);
        platform.dump_ib(&dt).map(|_| ()).map_err(|_| {
            anyhow::anyhow!(
                "1С: ошибка выгрузки .dt, проверьте права, монопольный доступ и журнал платформы"
            )
        })
    };
    let s = p.sessions;
    if !s.block {
        return dump(&platform);
    }
    let rac = if p.server_base && (s.terminate || s.deny_scheduled) {
        Some(RacBase::for_backup(&platform)?)
    } else {
        None
    };
    let scheduled = if s.deny_scheduled {
        rac.as_ref().map(RacBase::scheduled_denied).transpose()?
    } else {
        None
    };
    ensure_unlock_code(&mut platform.uc);
    crate::process::check_cancel()?;
    let lock = ComLock::acquire_backup(&platform)?;
    let operation = || {
        // Проверяем возможность повторного входа с /UC до отключения пользователей.
        let count = sessions::session_count(&platform)?;
        crate::process::check_cancel()?;
        if s.terminate && count > 0 {
            match &rac {
                Some(r) => r.disconnect_backup()?,
                None => sessions::terminate_local_file_processes(&platform)?,
            }
        }
        wait_empty(s.wait_seconds, || sessions::session_count(&platform))?;
        dump(&platform)
    };
    with_restore(
        || {
            if let (Some(r), Some(false)) = (&rac, scheduled) {
                with_restore(
                    || {
                        r.set_scheduled(true)?;
                        operation()
                    },
                    || r.set_scheduled(false),
                )
            } else {
                operation()
            }
        },
        || lock.restore(&platform),
    )
}

/// Ищет последнюю версию платформы в Program Files\1cv8\<версия>\bin\1cv8.exe.
pub fn find_platform() -> Option<PathBuf> {
    let mut found: Vec<(Vec<u32>, PathBuf)> = Vec::new();
    for var in ["ProgramFiles", "ProgramFiles(x86)"] {
        let Ok(pf) = std::env::var(var) else { continue };
        let root = Path::new(&pf).join("1cv8");
        let Ok(rd) = std::fs::read_dir(&root) else {
            continue;
        };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            let ver: Vec<u32> = name.split('.').filter_map(|x| x.parse().ok()).collect();
            if ver.len() != 4 {
                continue;
            }
            let exe = e.path().join("bin").join("1cv8.exe");
            if exe.exists() {
                found.push((ver, exe));
            }
        }
    }
    found.into_iter().max_by(|a, b| a.0.cmp(&b.0)).map(|x| x.1)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn old_jobs_are_passive() {
        let src: crate::job::Source =
            serde_json::from_str(r#"{"type":"one_c","ib_path":"db"}"#).unwrap();
        let crate::job::Source::OneC { sessions, .. } = src else {
            panic!()
        };
        assert!(!sessions.enabled());
        assert_eq!(sessions.wait_seconds, 60);
    }
    #[test]
    fn reject_unsafe_combinations() {
        let mut s = OneCSessions {
            terminate: true,
            ..Default::default()
        };
        assert!(s.validate(OneCMode::DumpDt, false).is_err());
        s.block = true;
        assert!(s.validate(OneCMode::DumpDt, false).is_ok());
        assert!(s.validate(OneCMode::CopyFile, false).is_err());
        s.deny_scheduled = true;
        assert!(s.validate(OneCMode::DumpDt, false).is_err());
        assert!(s.validate(OneCMode::DumpDt, true).is_ok());
    }
    #[test]
    fn occupied_or_unknown_base_prevents_dump() {
        assert!(wait_empty(0, || Ok(0)).is_ok());
        assert!(wait_empty(0, || Ok(2)).is_err());
        assert!(wait_empty(60, || bail!("COM")).is_err());
    }
    #[test]
    fn cancellation_cannot_skip_cleanup() {
        let flag = crate::process::CancelFlag::new();
        let _guard = crate::process::enter_cancel(flag.clone());
        let mut restored = false;
        let result = with_restore(
            || {
                flag.request("отмена");
                crate::process::check_cancel()
            },
            || {
                crate::process::check_cancel()?;
                restored = true;
                Ok(())
            },
        );
        assert!(result.is_err() && restored && crate::process::check_cancel().is_err());
        let err = with_restore(|| bail!("выгрузка"), || bail!("доступ")).unwrap_err();
        assert!(err.to_string().contains("выгрузка") && err.to_string().contains("доступ"));
    }
}
