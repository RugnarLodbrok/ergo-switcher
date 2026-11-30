use std::{
    env,
    io::{self, IsTerminal, Write},
    os::fd::AsRawFd,
};

use nix::libc;
use unicode_width::UnicodeWidthStr;

use super::{
    cli::Options,
    command::{Call, Response},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Status {
    Ok,
    Checked,
    Skipped,
    NeedRoot,
    Missing,
    Warning,
    Failed,
}

impl Status {
    fn label(self) -> (&'static str, u8) {
        match self {
            Self::Ok => (" OK ", 32),
            Self::Checked => ("CHECK OK", 32),
            Self::Skipped => ("SKIP", 32),
            Self::NeedRoot => ("SKIP, NEED ROOT", 33),
            Self::Missing => ("MISSING", 33),
            Self::Warning => ("WARNING", 33),
            Self::Failed => ("FAILED", 31),
        }
    }
}

pub(super) struct Report {
    pub options: Options,
    columns: Option<usize>,
    is_color: bool,
}

impl Report {
    pub fn new(options: Options) -> Self {
        let stdout = io::stdout();
        let is_terminal = stdout.is_terminal();
        let is_color = color_enabled(
            is_terminal,
            env::var_os("NO_COLOR").as_deref(),
            env::var_os("TERM").as_deref(),
        );
        Self {
            options,
            columns: is_terminal.then(|| terminal_width(&stdout)),
            is_color,
        }
    }

    pub fn status(&self, description: &str, status: Status) {
        notice(&status_line(
            description,
            status,
            self.columns,
            self.is_color,
        ));
        let _ = io::stdout().flush();
    }

    pub fn block(&self, name: &str, content: &str) {
        if self.options.is_verbose {
            notice(&format!("\n{name}\n{}\n", content.trim_end_matches('\n')));
        }
    }

    pub fn diagnostics(&self, call: &Call, response: &Response) {
        let mut streams = Vec::new();
        for (name, bytes) in [("stdout", &response.stdout), ("stderr", &response.stderr)] {
            if !bytes.is_empty() {
                streams.push(format!(
                    "{name}:\n{}",
                    String::from_utf8_lossy(bytes).trim_end_matches('\n')
                ));
            }
        }
        if !streams.is_empty() {
            self.block(&call.to_string(), &streams.join("\n"));
        }
    }
}

pub(super) fn notice(message: &str) {
    let _ = writeln!(io::stdout().lock(), "{message}");
}

pub(super) fn error(message: &str) {
    let _ = writeln!(io::stderr().lock(), "{message}");
}

fn terminal_width(stdout: &io::Stdout) -> usize {
    let mut size = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // TIOCGWINSZ writes a winsize to the supplied pointer.
    if unsafe { libc::ioctl(stdout.as_raw_fd(), libc::TIOCGWINSZ, &mut size) } == 0
        && size.ws_col > 0
    {
        return usize::from(size.ws_col);
    }
    80
}

fn color_enabled(
    is_terminal: bool,
    no_color: Option<&std::ffi::OsStr>,
    term: Option<&std::ffi::OsStr>,
) -> bool {
    is_terminal
        && no_color.is_none_or(|value| value.is_empty())
        && term.is_some_and(|value| !value.is_empty() && value != "dumb")
}

fn status_line(
    description: &str,
    status: Status,
    columns: Option<usize>,
    is_color: bool,
) -> String {
    let (label, color) = status.label();
    let separator = if let Some(columns) = columns {
        let status_column = columns.saturating_sub(label.len() + "... []".len());
        let last_line = description.rsplit('\n').next().unwrap_or_default();
        match status_column.checked_sub(last_line.width()) {
            Some(gap) if gap > 0 => " ".repeat(gap),
            _ => format!("\n{}", " ".repeat(status_column)),
        }
    } else {
        " ".into()
    };
    let label = if is_color {
        let padding = usize::from(status == Status::Ok);
        let spaces = " ".repeat(padding);
        format!("{spaces}\x1b[{color}m{}\x1b[0m{spaces}", label.trim())
    } else {
        label.into()
    };
    format!("{description}{separator}... [{label}]")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn terminal_color_obeys_no_color_and_dumb_term() {
        let terminal = Some(OsStr::new("xterm-256color"));
        assert!(color_enabled(true, None, terminal));
        assert!(color_enabled(true, Some(OsStr::new("")), terminal));
        assert!(!color_enabled(true, Some(OsStr::new("1")), terminal));
        assert!(!color_enabled(true, None, Some(OsStr::new("dumb"))));
        assert!(!color_enabled(false, None, terminal));
    }

    #[test]
    fn statuses_align_wrap_and_color_only_the_label() {
        assert_eq!(
            status_line("路径", Status::Ok, Some(16), false),
            "路径  ... [ OK ]"
        );
        assert_eq!(
            status_line("Too long", Status::Failed, Some(14), false),
            "Too long\n  ... [FAILED]"
        );
        assert_eq!(
            status_line("Check", Status::Warning, None, true),
            "Check ... [\x1b[33mWARNING\x1b[0m]"
        );
        assert_eq!(
            status_line("Check", Status::NeedRoot, None, false),
            "Check ... [SKIP, NEED ROOT]"
        );
    }
}
