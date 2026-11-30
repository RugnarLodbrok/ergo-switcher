use super::{Call, Labeling, MATCHPATHCON, Plan, RESTORECON, Status};

impl Plan<'_> {
    pub(super) fn check_selinux(&mut self) -> Result<Status, String> {
        if !self.tool_exists(MATCHPATHCON, false)? {
            self.labeling = Labeling::Unavailable(MATCHPATHCON);
            return Ok(Status::Ok);
        }
        if self.is_root_available && !self.tool_exists(RESTORECON, true)? {
            self.labeling = Labeling::Unavailable(RESTORECON);
            return Ok(Status::Ok);
        }
        let call = Call::new(MATCHPATHCON, ["--"]).arg(&self.paths.binary);
        let response = self
            .executor
            .run(&call)
            .map_err(|error| format!("{call}: {error}"))?;
        self.report.diagnostics(&call, &response);
        if response.code != Some(0) {
            self.labeling = Labeling::Skip;
            return Ok(Status::Ok);
        }
        if !self.is_root_available {
            self.labeling = Labeling::Unknown;
            return Ok(Status::NeedRoot);
        }
        self.labeling = Labeling::Apply;
        Ok(Status::Ok)
    }

    fn tool_exists(&self, tool: &'static str, is_privileged: bool) -> Result<bool, String> {
        let mut call = Call::new("sh", ["-c", "command -v \"$1\"", "sh", tool]);
        if is_privileged {
            call = call.sudo();
        }
        let response = self
            .executor
            .run(&call)
            .map_err(|error| format!("{call}: {error}"))?;
        match response.code {
            Some(0) => Ok(true),
            Some(1) if response.stderr.is_empty() => Ok(false),
            _ => Err(format!("{call}: {}", response.check().unwrap_err())),
        }
    }

    pub(super) fn label_call(&self, is_verify: bool) -> Call {
        if is_verify {
            Call::new(MATCHPATHCON, ["-V", "--"]).arg(&self.paths.binary)
        } else {
            Call::new(RESTORECON, std::iter::empty::<&str>())
                .arg(&self.paths.binary)
                .sudo()
        }
    }

    pub(super) fn describe_label(&self, is_verify: bool) -> String {
        if let Labeling::Unavailable(tool) = self.labeling
            && !is_verify
        {
            return format!("SELinux labeling skipped: {tool} not found");
        }
        self.label_call(is_verify).to_string()
    }

    pub(super) fn label(&self, is_verify: bool) -> Result<Status, String> {
        match self.labeling {
            Labeling::Unavailable(_) if !is_verify => Ok(Status::Warning),
            Labeling::Apply if !self.options.is_dry_run => {
                self.call(&self.label_call(is_verify), true)
            }
            _ => Ok(Status::Skipped),
        }
    }
}
