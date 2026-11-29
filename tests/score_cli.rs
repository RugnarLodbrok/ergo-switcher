use std::{
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
    time::Duration,
};

use nix::pty::{OpenptyResult, openpty};

const READ_TIMEOUT: Duration = Duration::from_secs(5);

struct Fixture {
    home: tempfile::TempDir,
}

impl Fixture {
    fn empty() -> Self {
        Self {
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn configured() -> Self {
        let fixture = Self::empty();
        let config_dir = fixture.config_dir();
        fs::create_dir_all(&config_dir).unwrap();
        fs::write(
            config_dir.join("config.toml"),
            "\
hotkeys.switch_key = 'KEY_PAUSE'
general.auto_switch = false
heuristics.threshold = 2.5

[[dict]]
target = 'us'
file = 'us.txt'

[[dict]]
target = 'ru'
file = 'ru.txt'
",
        )
        .unwrap();
        fs::write(config_dir.join("us.txt"), "bkbfoo 1\n").unwrap();
        fs::write(config_dir.join("ru.txt"), "или 1\n").unwrap();
        fs::write(
            config_dir.with_file_name("kxkbrc"),
            "[Layout]\nLayoutList=us,ru\nModel=pc105\n",
        )
        .unwrap();
        fixture
    }

    fn config_dir(&self) -> PathBuf {
        self.home.path().join(".config/ergo-switcher")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ergo-switcher"));
        command
            .arg("score")
            .env("HOME", self.home.path())
            .env("XDG_CONFIG_HOME", self.home.path().join(".config"))
            .env_remove("DBUS_SESSION_BUS_ADDRESS");
        command
    }
}

#[test]
fn prints_english_help_without_configuration() {
    let fixture = Fixture::empty();
    for flag in ["-h", "--help"] {
        let output = fixture.command().arg(flag).output().unwrap();
        assert_eq!(output.status.code(), Some(0));
        assert!(output.stderr.is_empty());
        let help = String::from_utf8(output.stdout).unwrap();
        for expected in [
            "Usage: ergo-switcher score [OPTIONS]",
            "-l, --learned-rules",
            "--threshold <NUMBER>",
            "-p, --punctuation-split-scoring <BOOL>",
            "true or false",
            "use the configured value",
            "FROM TO WORD [INDEX ...]",
            "ru us куищще",
            "END OK or END ERROR",
            "Exit status:",
        ] {
            assert!(help.contains(expected), "{help}");
        }
    }
}

#[test]
fn rejects_invalid_arguments_before_reading_configuration() {
    let fixture = Fixture::empty();
    for arguments in [
        &["--unknown"][..],
        &["-l", "true"],
        &["--learned-rules=false"],
        &["-t", "0"],
        &["-t", "-1"],
        &["--threshold", "inf"],
        &["--threshold", "NaN"],
        &["--threshold", "text"],
        &["-p"],
        &["-p", "1"],
        &["--punctuation-split-scoring"],
        &["--punctuation-split-scoring", "TRUE"],
    ] {
        let output = fixture.command().args(arguments).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{arguments:?}");
        assert!(output.stdout.is_empty());
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.contains("error:"), "{stderr}");
        assert!(!stderr.contains("config.toml"), "{stderr}");
    }
}

#[test]
fn reports_missing_kde_configuration_as_a_startup_error() {
    let fixture = Fixture::configured();
    let kde_path = fixture.config_dir().with_file_name("kxkbrc");
    fs::remove_file(&kde_path).unwrap();
    let output = fixture.command().output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(output.stdout.is_empty());
    assert!(
        String::from_utf8(output.stderr)
            .unwrap()
            .contains(kde_path.to_str().unwrap())
    );
}

#[test]
fn loads_application_and_kde_configuration_from_the_selected_xdg_directory() {
    let fixture = Fixture::configured();
    let selected = fixture.home.path().join("other-config");
    let original = fixture.config_dir();
    fs::create_dir_all(&selected).unwrap();
    fs::rename(&original, selected.join("ergo-switcher")).unwrap();
    fs::rename(original.with_file_name("kxkbrc"), selected.join("kxkbrc")).unwrap();

    fs::create_dir_all(&original).unwrap();
    fs::write(original.join("config.toml"), "invalid TOML").unwrap();
    fs::write(
        original.with_file_name("kxkbrc"),
        "invalid KDE configuration",
    )
    .unwrap();

    let output = fixture
        .command()
        .env("XDG_CONFIG_HOME", &selected)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert_eq!(
        fs::read_to_string(original.join("config.toml")).unwrap(),
        "invalid TOML"
    );
}

fn spawn_reader(reader: impl Read + Send + 'static) -> Receiver<String> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(reader).lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

fn read_response(lines: &Receiver<String>) -> (Vec<String>, String) {
    let mut response = Vec::new();
    loop {
        let line = lines
            .recv_timeout(READ_TIMEOUT)
            .expect("expected a complete score response");
        if line == "END OK" || line == "END ERROR" {
            return (response, line);
        }
        response.push(line);
    }
}

#[test]
fn uses_configured_or_overridden_split_scoring_for_every_request() {
    let fixture = Fixture::configured();
    let config_dir = fixture.config_dir();
    let config_path = config_dir.join("config.toml");
    let base_config = fs::read_to_string(&config_path).unwrap();
    fs::write(config_dir.join("us.txt"), "a 6\na.b 1\nb 6\nz 3\n").unwrap();
    fs::write(config_dir.join("ru.txt"), "фюи 1\nя 15\n").unwrap();

    for (is_configured, args, is_split_enabled) in [
        (false, &[][..], false),
        (true, &[][..], true),
        (false, &["-p", "true"][..], true),
        (true, &["--punctuation-split-scoring", "false"][..], false),
    ] {
        let config = format!(
            "heuristics.punctuation_split_scoring = {is_configured}\nheuristics.split_score_penalty = 0\n{base_config}"
        );
        fs::write(&config_path, &config).unwrap();
        let mut child = fixture
            .command()
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut input = child.stdin.take().unwrap();
        writeln!(input, "ru us фюи\nus ru a.b 0").unwrap();
        drop(input);
        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        assert_eq!(stdout.lines().filter(|line| *line == "END OK").count(), 2);
        let exact_rows: Vec<Vec<_>> = stdout
            .lines()
            .filter(|line| line.starts_with("фюи␣") || line.starts_with("a.b␣"))
            .map(|line| line.split_whitespace().collect())
            .collect();
        let (us_score, forward_delta, reverse_delta, above) = if is_split_enabled {
            ("-1.42", "2.58", "-2.58", "yes")
        } else {
            ("-4.00", "0.00", "0.00", "no")
        };
        assert_eq!(
            exact_rows,
            [
                ["фюи␣", "a.b␣", "-4.00", us_score, forward_delta, above],
                ["a.b␣", "фюи␣", us_score, "-4.00", reverse_delta, "no"],
            ],
        );
        assert_eq!(fs::read_to_string(&config_path).unwrap(), config);
    }
}

#[test]
fn streams_pipe_responses_without_reloading_or_waiting_for_eof() {
    let fixture = Fixture::configured();
    let config_path = fixture.config_dir().join("config.toml");
    let original_config = fs::read(&config_path).unwrap();
    let mut child = fixture
        .command()
        .args(["--threshold", "3"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let lines = spawn_reader(child.stdout.take().unwrap());

    writeln!(input, "   \nru ru или").unwrap();
    assert_eq!(read_response(&lines), (Vec::new(), "END ERROR".into()));
    writeln!(input, "us ru bkb").unwrap();
    let (table, marker) = read_response(&lines);
    assert_eq!(marker, "END OK");
    assert_eq!(table[0], "us → ru | threshold: 3.00");
    assert!(!table[2].contains("Learned"));
    assert!(table.last().unwrap().contains("bkb␣"));

    fs::remove_file(fixture.config_dir().join("ru.txt")).unwrap();
    fs::remove_file(fixture.config_dir().join("us.txt")).unwrap();
    writeln!(input, "ru us или").unwrap();
    let (table, marker) = read_response(&lines);
    assert_eq!(marker, "END OK");
    assert_eq!(table[0], "ru → us | threshold: 3.00");
    drop(input);

    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    let diagnostics = String::from_utf8(output.stderr).unwrap();
    assert_eq!(diagnostics.matches("Dictionaries loaded.").count(), 1);
    assert!(diagnostics.contains("Use two different dictionary layouts (us, ru)."));
    assert!(!diagnostics.contains("> "));
    assert!(!diagnostics.contains("Building index"));
    assert_eq!(fs::read(config_path).unwrap(), original_config);
}

fn prompt(child: &mut Child) -> File {
    let mut diagnostics = child.stderr.take().unwrap();
    let mut prefix = [0; b"Dictionaries loaded.\n> ".len()];
    diagnostics.read_exact(&mut prefix).unwrap();
    assert_eq!(&prefix, b"Dictionaries loaded.\n> ");
    // The pipe remains open so the command can report the request error.
    File::from(std::os::fd::OwnedFd::from(diagnostics))
}

#[test]
fn terminal_stdin_prompts_even_when_the_table_is_redirected() {
    let fixture = Fixture::configured();
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let mut terminal = File::from(master);
    let mut table_file = tempfile::tempfile().unwrap();
    let mut child = fixture
        .command()
        .arg("--learned-rules")
        .stdin(File::from(slave))
        .stdout(table_file.try_clone().unwrap())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut diagnostics = prompt(&mut child);
    terminal.write_all(b"en ru ds\nus ru bkb\n\x04").unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(0));

    let mut stderr = String::new();
    diagnostics.read_to_string(&mut stderr).unwrap();
    assert!(stderr.contains("Unknown layout: `en`. Available layouts: us, ru."));
    assert_eq!(stderr.matches("> ").count(), 2);
    let mut table = String::new();
    std::io::Seek::rewind(&mut table_file).unwrap();
    table_file.read_to_string(&mut table).unwrap();
    assert!(table.contains("bkb␣"));
    assert!(table.contains("Learned"));
    assert!(!table.contains("END "));
}

#[test]
fn file_input_prints_markers_even_when_stdout_is_a_terminal() {
    let fixture = Fixture::configured();
    let request_file = fixture.home.path().join("requests");
    fs::write(
        &request_file,
        b"us ru bkb\n\xff\nru us \xd0\xb8\xd0\xbb\xd0\xb8",
    )
    .unwrap();
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let mut terminal = File::from(master);
    let output = fixture
        .command()
        .stdin(File::open(request_file).unwrap())
        .stdout(File::from(slave))
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(stderr.contains("Request must be valid UTF-8"));
    assert!(!stderr.contains("> "));

    let mut bytes = Vec::new();
    if let Err(error) = terminal.read_to_end(&mut bytes) {
        assert_eq!(error.raw_os_error(), Some(nix::libc::EIO));
    }
    let text = String::from_utf8(bytes).unwrap();
    let markers: Vec<_> = text
        .lines()
        .filter(|line| line.starts_with("END "))
        .collect();
    assert_eq!(markers, ["END OK", "END ERROR", "END OK"]);
}

fn terminal_output(mut terminal: File) -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0; 1024];
        loop {
            match terminal.read(&mut buffer) {
                Ok(0) => break,
                Ok(read) => {
                    if sender.send(buffer[..read].to_vec()).is_err() {
                        break;
                    }
                }
                Err(error) if error.raw_os_error() == Some(nix::libc::EIO) => break,
                Err(error) => panic!("read terminal: {error}"),
            }
        }
    });
    receiver
}

fn read_terminal_through(output: &Receiver<Vec<u8>>, expected: &str) -> String {
    let mut bytes = Vec::new();
    loop {
        bytes.extend(output.recv_timeout(READ_TIMEOUT).unwrap_or_else(|error| {
            panic!(
                "expected {expected:?}: {error}. Output: {:?}",
                String::from_utf8_lossy(&bytes)
            )
        }));
        if String::from_utf8_lossy(&bytes).contains(expected) {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
    }
}

#[test]
fn shows_both_dictionaries_loading_before_the_terminal_prompt() {
    let fixture = Fixture::configured();
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let mut terminal = File::from(master);
    let slave = File::from(slave);
    let mut child = fixture
        .command()
        .env("TERM", "xterm")
        .stdin(slave.try_clone().unwrap())
        .stderr(slave)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();

    let frames = terminal_output(terminal.try_clone().unwrap());
    let text = read_terminal_through(&frames, "> ");
    let mut position = 0;
    for expected in [
        "Reading us.txt",
        "100%",
        "Building index for us.txt",
        "Reading ru.txt",
        "100%",
        "Building index for ru.txt",
        "\r\x1b[2KDictionaries loaded.",
        "> ",
    ] {
        position += text[position..].find(expected).unwrap_or_else(|| {
            panic!("expected {expected:?} after position {position} in {text:?}")
        }) + expected.len();
    }
    terminal.write_all(b"\x04").unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn edits_history_and_restores_drafts_with_stdout_redirected() {
    let fixture = Fixture::configured();
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let mut input = File::from(master);
    let OpenptyResult {
        master,
        slave: stderr,
    } = openpty(None, None).unwrap();
    let diagnostics = terminal_output(File::from(master));
    let table_file = tempfile::NamedTempFile::new().unwrap();
    let mut child = fixture
        .command()
        .env("TERM", "xterm")
        .stdin(File::from(slave))
        .stderr(File::from(stderr))
        .stdout(table_file.reopen().unwrap())
        .spawn()
        .unwrap();

    let startup = read_terminal_through(&diagnostics, "> ");
    assert!(startup.contains("Dictionaries loaded."));
    input
        .write_all("us ru bkb\rru us или🙂\rru us или🙂\r".as_bytes())
        .unwrap();
    // Both copies of the failed request must be in history. Remove the unsupported character.
    input.write_all(b"\x1b[A\x1b[A\x7f\r").unwrap();
    // Edit a recalled entry, then return to the draft. Recall the submitted entry intact.
    input
        .write_all(b"us ru bkb\x1b[A\x7f\x1b[B\r\x1b[A\x1b[A\r\x04")
        .unwrap();

    let mut bytes = Vec::new();
    loop {
        match diagnostics.recv_timeout(READ_TIMEOUT) {
            Ok(chunk) => bytes.extend(chunk),
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(error) => panic!("expected score to finish at EOF: {error}"),
        }
    }
    assert!(child.wait().unwrap().success());
    let diagnostics = String::from_utf8(bytes).unwrap();
    assert_eq!(
        diagnostics.matches("Cannot resolve word").count(),
        2,
        "{diagnostics}"
    );
    assert!(diagnostics.contains("> ru us или"), "{diagnostics}");
    assert!(diagnostics.contains("> us ru bkb"), "{diagnostics}");

    let table = fs::read_to_string(table_file.path()).unwrap();
    let directions: Vec<_> = table
        .lines()
        .filter(|line| line.contains("| threshold:"))
        .collect();
    assert_eq!(
        directions,
        [
            "us → ru | threshold: 2.50",
            "ru → us | threshold: 2.50",
            "us → ru | threshold: 2.50",
            "ru → us | threshold: 2.50",
        ],
        "{table}"
    );
    assert_eq!(table.matches("или␣").count(), 4, "{table}");
    assert!(!table.contains("> ") && !table.contains("END ") && !table.contains('\x1b'));
}

#[test]
fn clears_the_progress_line_before_reporting_a_load_error() {
    let fixture = Fixture::configured();
    fs::write(fixture.config_dir().join("us.txt"), "invalid record\n").unwrap();
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let slave = File::from(slave);
    let output = terminal_output(File::from(master));
    let mut child = fixture
        .command()
        .stdin(slave.try_clone().unwrap())
        .stderr(slave)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    let text = read_terminal_through(&output, "Invalid dictionary record on line 1");
    assert!(text.contains("Reading us.txt"));
    assert!(text.contains("\r\x1b[2Kscore: "));
    assert_eq!(child.wait().unwrap().code(), Some(1));
}

#[test]
fn suppresses_progress_when_only_stderr_is_a_terminal() {
    let fixture = Fixture::configured();
    let OpenptyResult { master, slave } = openpty(None, None).unwrap();
    let output = terminal_output(File::from(master));
    let status = fixture
        .command()
        .stdin(Stdio::null())
        .stderr(File::from(slave))
        .status()
        .unwrap();
    assert!(status.success());
    let text = read_terminal_through(&output, "Dictionaries loaded.\r\n");
    assert_eq!(text, "Dictionaries loaded.\r\n");
}
