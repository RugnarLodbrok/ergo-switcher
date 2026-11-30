use std::{
    ffi::{OsStr, OsString},
    fmt, io,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Call {
    program: &'static str,
    arguments: Vec<OsString>,
}

impl Call {
    pub fn new(
        program: &'static str,
        arguments: impl IntoIterator<Item = impl Into<OsString>>,
    ) -> Self {
        Self {
            program,
            arguments: arguments.into_iter().map(Into::into).collect(),
        }
    }

    pub fn sudo(self) -> Self {
        Self::new(
            "sudo",
            [OsString::from("-n"), self.program.into()]
                .into_iter()
                .chain(self.arguments),
        )
    }

    pub fn arg(mut self, argument: impl Into<OsString>) -> Self {
        self.arguments.push(argument.into());
        self
    }

    fn command(&self) -> Command {
        let mut command = Command::new(self.program);
        command.args(&self.arguments);
        command
    }

    #[cfg(test)]
    pub fn arguments(&self) -> (&str, &[OsString]) {
        (self.program, &self.arguments)
    }
}

impl fmt::Display for Call {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.program)?;
        for argument in &self.arguments {
            write!(formatter, " {}", quote(argument))?;
        }
        Ok(())
    }
}

fn quote(argument: &OsStr) -> String {
    let text = argument.to_string_lossy();
    if !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_+-.,/:=@%".contains(&byte))
    {
        return text.into_owned();
    }
    format!("'{}'", text.replace('\'', "'\\''"))
}

pub(super) struct Response {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl Response {
    pub fn check(&self) -> Result<(), String> {
        if self.code == Some(0) {
            return Ok(());
        }
        let status = self.code.map_or_else(
            || "terminated by signal".into(),
            |code| format!("exit status {code}"),
        );
        let diagnostics = [&self.stderr, &self.stdout]
            .map(|bytes| String::from_utf8_lossy(bytes))
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .map(|text| text.trim().to_owned())
            .collect::<Vec<_>>()
            .join("\n");
        if diagnostics.is_empty() {
            return Err(status);
        }
        Err(format!("{status}: {diagnostics}"))
    }
}

pub(super) trait Executor {
    fn run(&self, call: &Call) -> io::Result<Response>;
    fn authenticate(&self) -> io::Result<bool>;
}

pub(super) struct System;

impl Executor for System {
    fn run(&self, call: &Call) -> io::Result<Response> {
        // The foreground installer handles Ctrl+C while its current operation finishes.
        let output = call
            .command()
            .process_group(0)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .output()?;
        Ok(Response {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }

    fn authenticate(&self) -> io::Result<bool> {
        Ok(Call::new("sudo", ["-v"]).command().status()?.success())
    }
}
