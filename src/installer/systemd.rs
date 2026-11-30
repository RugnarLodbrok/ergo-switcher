use std::{
    ffi::OsString,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

use super::{
    command::{Call, Executor},
    context::{SESSION_SERVICE, SYSTEM_SERVICE, same_file},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Manager {
    User,
    System,
}

impl Manager {
    pub const BOTH: [Self; 2] = [Self::User, Self::System];

    pub fn service(self) -> &'static str {
        match self {
            Self::User => SESSION_SERVICE,
            Self::System => SYSTEM_SERVICE,
        }
    }

    pub fn call(self, verb: &'static str) -> Call {
        let scope = match self {
            Self::User => "--user",
            Self::System => "--system",
        };
        Call::new("systemctl", [scope, verb])
    }

    pub fn mutate(self, verb: &'static str) -> Call {
        let call = self.call(verb);
        match self {
            Self::User => call,
            Self::System => call.sudo(),
        }
    }

    pub fn change_service(self, verb: &'static str) -> Call {
        self.mutate(verb).arg(self.service())
    }

    pub fn state(self, executor: &dyn Executor) -> Result<UnitState, String> {
        let call = self
            .call("show")
            .arg("--all")
            .arg("--property=LoadState,ActiveState,UnitFileState,FragmentPath")
            .arg(self.service());
        let response = executor
            .run(&call)
            .map_err(|error| format!("{call}: {error}"))?;
        let state = UnitState::parse(&response.stdout)
            .map_err(|error| response.check().err().unwrap_or(error))
            .map_err(|error| format!("{call}: {error}"))?;
        if !(state.is_missing()
            && matches!(response.code, Some(1 | 4))
            && response.stderr.is_empty())
        {
            response
                .check()
                .map_err(|error| format!("{call}: {error}"))?;
        }
        Ok(state)
    }
}

#[derive(Debug)]
pub(super) struct UnitState {
    load: String,
    active: String,
    enablement: String,
    fragment: Option<PathBuf>,
}

impl UnitState {
    fn parse(output: &[u8]) -> Result<Self, String> {
        let mut load = None;
        let mut active = None;
        let mut enablement = None;
        let mut fragment = None;
        let invalid = || "systemd returned ambiguous or incomplete unit state".to_owned();
        let output = output.strip_suffix(b"\n").unwrap_or(output);
        for line in output.split(|&byte| byte == b'\n') {
            let mut parts = line.splitn(2, |&byte| byte == b'=');
            let field = match parts.next() {
                Some(b"LoadState") => &mut load,
                Some(b"ActiveState") => &mut active,
                Some(b"UnitFileState") => &mut enablement,
                Some(b"FragmentPath") => &mut fragment,
                _ => return Err(invalid()),
            };
            if field.replace(parts.next().ok_or_else(invalid)?).is_some() {
                return Err(invalid());
            }
        }
        match (load, active, enablement, fragment) {
            (Some(load), Some(active), Some(enablement), Some(fragment))
                if !load.is_empty() && !active.is_empty() =>
            {
                Ok(Self {
                    load: String::from_utf8_lossy(load).into_owned(),
                    active: String::from_utf8_lossy(active).into_owned(),
                    enablement: String::from_utf8_lossy(enablement).into_owned(),
                    fragment: (!fragment.is_empty())
                        .then(|| PathBuf::from(OsString::from_vec(fragment.to_vec()))),
                })
            }
            _ => Err(invalid()),
        }
    }

    pub fn is_missing(&self) -> bool {
        self.load == "not-found" && self.fragment.is_none()
    }

    pub fn check_fragment(&self, expected: &Path, is_install: bool) -> Result<(), String> {
        let Some(fragment) = &self.fragment else {
            if !is_install && self.is_missing() {
                return Ok(());
            }
            return Err(format!(
                "systemd did not identify a unit file for {}",
                expected.display()
            ));
        };
        if fragment == expected && (!is_install || self.load == "loaded") {
            return Ok(());
        }
        if let Ok(found) = fragment.metadata()
            && let Ok(wanted) = expected.metadata()
            && same_file(&found, &wanted)
            && (!is_install || self.load == "loaded")
        {
            return Ok(());
        }
        Err(format!(
            "Expected unit file {}; systemd reports {} (LoadState={})",
            expected.display(),
            fragment.display(),
            self.load
        ))
    }

    pub fn check_stopped(&self) -> Result<(), String> {
        if matches!(self.active.as_str(), "inactive" | "failed") {
            Ok(())
        } else {
            Err(format!(
                "systemd did not confirm the service stopped (ActiveState={})",
                self.active
            ))
        }
    }

    pub fn check_unoccupied(&self) -> Result<(), String> {
        if self.is_missing() && self.active == "inactive" && self.enablement.is_empty() {
            Ok(())
        } else {
            Err(format!(
                "systemd already knows this unit (LoadState={}, ActiveState={}, UnitFileState={})",
                self.load, self.active, self.enablement
            ))
        }
    }

    pub fn is_disabled(&self) -> bool {
        (self.is_missing() && self.enablement.is_empty())
            || matches!(self.enablement.as_str(), "disabled" | "static")
    }

    pub fn check_disabled(&self) -> Result<(), String> {
        if self.is_disabled() {
            Ok(())
        } else {
            Err(format!(
                "systemd did not confirm autostart was disabled (UnitFileState={})",
                self.enablement
            ))
        }
    }
}
