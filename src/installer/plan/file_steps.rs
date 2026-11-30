use std::{
    fs, io,
    path::{Path, PathBuf},
};

use super::{Plan, Status};
use crate::installer::{
    command::Call,
    context::{BinaryRemoval, Component},
    files,
};

impl Plan<'_> {
    pub(super) fn install_path(&self, component: Component) -> Result<Status, String> {
        let Some(path) = component.path(&self.paths) else {
            return Ok(Status::Skipped);
        };
        let is_privileged = component.is_privileged() && self.is_root_available;
        match files::exists(self.executor, path, is_privileged) {
            Ok(true) => Err(format!(
                "Installation path already exists: {}",
                path.display()
            )),
            Ok(false) => Ok(Status::Ok),
            Err(error)
                if component.is_privileged()
                    && !is_privileged
                    && error.kind() == io::ErrorKind::PermissionDenied =>
            {
                Ok(Status::NeedRoot)
            }
            Err(error) => Err(error.to_string()),
        }
    }

    pub(super) fn create(
        &mut self,
        component: Component,
        description: &str,
    ) -> Result<Status, String> {
        let Some(path) = component.path(&self.paths).map(Path::to_owned) else {
            return Ok(Status::Skipped);
        };
        let is_dry_run = self.options.is_dry_run;
        if is_dry_run {
            self.show_install_content(component, &path);
        }
        let source = if is_dry_run {
            PathBuf::from(format!("<staged {}>", component.staging_name()))
        } else {
            self.prepare_staging_file(component)?
        };
        let call = files::copy(component, &source, &path);
        self.report.block(description, &call.to_string());
        if is_dry_run {
            if self.failed_install_paths.contains(&component) {
                return Ok(Status::Skipped);
            }
            if component.is_privileged() && !self.is_root_available {
                return Ok(Status::NeedRoot);
            }
            files::inspect_parent(self.executor, &path, component.is_privileged(), true)?;
            return Ok(Status::Checked);
        }

        for directory in self.missing_parents(component, &path)?.into_iter().rev() {
            let mut remove = Call::new(
                "sh",
                [
                    "-c",
                    "[ ! -e \"$1\" ] && [ ! -L \"$1\" ] || rmdir -- \"$1\"",
                    "sh",
                ],
            )
            .arg(directory);
            if component.is_privileged() {
                remove = remove.sudo();
            }
            self.rollback.push(remove);
        }
        self.rollback
            .push(files::remove(&path, component.is_privileged()));
        let status = self.call(&call, false)?;
        self.show_install_content(component, &path);
        Ok(status)
    }

    fn prepare_staging_file(&mut self, component: Component) -> Result<PathBuf, String> {
        if self.staging.is_none() {
            self.staging = Some(
                tempfile::tempdir()
                    .map_err(|error| format!("Cannot stage installation files: {error}"))?,
            );
        }
        let directory = self
            .staging
            .as_ref()
            .expect("staging directory was prepared");
        let staged = directory.path().join(component.staging_name());
        if let Some(contents) = self
            .contents
            .as_ref()
            .and_then(|contents| contents.get(component))
        {
            fs::write(&staged, contents)
        } else {
            self.source
                .as_mut()
                .expect("running binary was opened")
                .stage(&staged)
        }
        .map_err(|error| format!("Cannot write {}: {error}", staged.display()))?;
        Ok(staged)
    }

    fn show_install_content(&self, component: Component, path: &Path) {
        if let Some(text) = self
            .contents
            .as_ref()
            .and_then(|contents| contents.get(component))
        {
            self.report.block(&path.display().to_string(), text);
        }
    }

    fn missing_parents(&self, component: Component, path: &Path) -> Result<Vec<PathBuf>, String> {
        let mut missing = Vec::new();
        for parent in path.ancestors().skip(1) {
            if files::exists(self.executor, parent, component.is_privileged())
                .map_err(|error| error.to_string())?
            {
                break;
            }
            missing.push(parent.to_owned());
        }
        Ok(missing)
    }

    pub(super) fn remove(&self, component: Component, description: &str) -> Result<Status, String> {
        if matches!(component, Component::Binary) {
            match self.binary_removal {
                BinaryRemoval::Keep => return Ok(Status::Skipped),
                BinaryRemoval::Missing => return Ok(Status::Missing),
                BinaryRemoval::Remove => {}
            }
        }
        let Some(path) = component.path(&self.paths) else {
            return Ok(Status::Skipped);
        };
        let is_privileged = component.is_privileged();
        let can_probe_privileged = is_privileged && self.is_root_available;
        let call = files::remove(path, is_privileged);
        let is_present = match files::exists(self.executor, path, can_probe_privileged) {
            Ok(is_present) => is_present,
            Err(error)
                if is_privileged
                    && !can_probe_privileged
                    && error.kind() == io::ErrorKind::PermissionDenied =>
            {
                self.report.block(description, &call.to_string());
                return Ok(Status::NeedRoot);
            }
            Err(error) => return Err(error.to_string()),
        };
        if !is_present {
            return Ok(Status::Missing);
        }
        self.show_removed_content(component, path, can_probe_privileged);
        self.report.block(description, &call.to_string());
        if self.options.is_dry_run {
            if is_privileged && !can_probe_privileged {
                return Ok(Status::NeedRoot);
            }
            files::inspect_parent(self.executor, path, is_privileged, false)?;
            return Ok(Status::Checked);
        }
        self.call(&call, false)
    }

    fn show_removed_content(&self, component: Component, path: &Path, is_privileged: bool) {
        if !self.options.is_verbose || matches!(component, Component::Binary) {
            return;
        }
        match files::read_text(self.executor, path, is_privileged) {
            Ok(text) => self.report.block(&path.display().to_string(), &text),
            Err(reason) => super::error(&reason.to_string()),
        }
    }
}
