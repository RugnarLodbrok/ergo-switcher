use super::*;
use crate::config::RuntimeSettings;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use zbus::zvariant::Value;

const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
const TEST_TIMEOUT: Duration = Duration::from_secs(5);

#[path = "../../../tests/support/session_bus.rs"]
mod session_bus;

struct TestBus {
    bus: session_bus::SessionBus,
    cache: tempfile::TempDir,
}

impl TestBus {
    fn start() -> Self {
        Self {
            bus: session_bus::SessionBus::start(),
            cache: tempfile::tempdir().unwrap(),
        }
    }

    fn connect(&self) -> Connection {
        self.bus.connect()
    }

    fn icon_cache(&self) -> IconCache {
        IconCache::in_directory(self.cache.path())
    }

    fn export(&self, connection: &Connection, menu: menu::Menu) {
        export(
            connection,
            menu,
            Item {
                error: None,
                icon: Icon::Light,
                cache: self.icon_cache(),
            },
        )
        .unwrap();
    }

    fn watcher(&self) -> (Connection, Arc<Mutex<Vec<String>>>) {
        let registrations = Arc::new(Mutex::new(Vec::new()));
        let connection = self.connect();
        connection
            .object_server()
            .at(WATCHER_PATH, Watcher(registrations.clone()))
            .unwrap();
        connection.request_name(WATCHER).unwrap();
        (connection, registrations)
    }
}

struct Watcher(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: &str) {
        self.0.lock().unwrap().push(service.into());
    }
}

#[test]
fn registers_when_watcher_appears_and_after_it_is_replaced() {
    let bus = TestBus::start();
    let tray = bus.connect();
    let (sender, _events) = InputEvents::new();
    bus.export(&tray, menu::Menu::new(sender));
    let mut owner = None;
    assert!(register(&tray, &mut owner).is_err());
    let (watcher, registrations) = bus.watcher();
    register(&tray, &mut owner).unwrap();
    register(&tray, &mut owner).unwrap();
    assert_eq!(*registrations.lock().unwrap(), [ITEM_PATH]);
    watcher.release_name(WATCHER).unwrap();
    let (_replacement, registrations) = bus.watcher();
    register(&tray, &mut owner).unwrap();
    assert_eq!(*registrations.lock().unwrap(), [ITEM_PATH]);
}

#[test]
fn exports_icon_and_reload_menu_and_dispatches_only_clicks() {
    let bus = TestBus::start();
    let tray = bus.connect();
    let (sent, received) = mpsc::channel();
    let (quit_sent, quit_received) = mpsc::channel();
    bus.export(
        &tray,
        menu::Menu {
            restart: Arc::new(move || {
                sent.send(()).unwrap();
                Ok(())
            }),
            stop: Arc::new(move || {
                quit_sent.send(()).unwrap();
                Ok(())
            }),
            runtime: None,
            icon_theme_path: String::new(),
        },
    );
    let client = bus.connect();
    let destination = tray.unique_name().unwrap().as_str();
    let item = Proxy::new(&client, destination, ITEM_PATH, ITEM_INTERFACE).unwrap();
    assert_eq!(
        item.get_property::<String>("IconName").unwrap(),
        Icon::Light.name()
    );
    assert!(item.get_property::<bool>("ItemIsMenu").unwrap());
    assert_eq!(
        item.get_property::<ObjectPath<'_>>("Menu")
            .unwrap()
            .as_str(),
        MENU_PATH
    );
    let tooltip: (String, Pixmaps, String, String) = item.get_property("ToolTip").unwrap();
    assert_eq!(tooltip.2, APP_TITLE);
    let menu = Proxy::new(&client, destination, MENU_PATH, MENU_INTERFACE).unwrap();
    let (_, layout): (u32, menu::Layout) = menu
        .call("GetLayout", &(0_i32, -1_i32, Vec::<String>::new()))
        .unwrap();
    assert_eq!(layout.2.len(), 2);
    let mut children = layout.2.into_iter();
    let child = menu::Layout::try_from(children.next().unwrap()).unwrap();
    assert_eq!(child.0, 1);
    assert_eq!(
        <&str>::try_from(child.1.get("label").unwrap()).unwrap(),
        "Reload"
    );
    let child = menu::Layout::try_from(children.next().unwrap()).unwrap();
    assert_eq!(child.0, 2);
    assert_eq!(
        <&str>::try_from(child.1.get("label").unwrap()).unwrap(),
        "Quit"
    );
    let (_, shallow): (u32, menu::Layout) = menu
        .call("GetLayout", &(0_i32, 0_i32, Vec::<String>::new()))
        .unwrap();
    assert!(shallow.2.is_empty());
    menu.call::<_, _, ()>("Event", &(1_i32, "hovered", Value::from(0_i32), 0_u32))
        .unwrap();
    assert!(received.try_recv().is_err());
    menu.call::<_, _, ()>("Event", &(1_i32, "clicked", Value::from(0_i32), 0_u32))
        .unwrap();
    received.recv_timeout(TEST_TIMEOUT).unwrap();
    menu.call::<_, _, ()>("Event", &(2_i32, "hovered", Value::from(0_i32), 0_u32))
        .unwrap();
    assert!(quit_received.try_recv().is_err());
    menu.call::<_, _, ()>("Event", &(2_i32, "clicked", Value::from(0_i32), 0_u32))
        .unwrap();
    quit_received.recv_timeout(TEST_TIMEOUT).unwrap();
    assert!(
        menu.call::<_, _, ()>("Event", &(99_i32, "clicked", Value::from(0_i32), 0_u32))
            .is_err()
    );
    assert!(received.try_recv().is_err());
}

#[test]
fn error_item_exposes_error_icon_and_details() {
    let bus = TestBus::start();
    let tray = bus.connect();
    let error = "Invalid switch_key";
    let (sender, _events) = InputEvents::new();
    let cache = bus.icon_cache();
    let directory = cache.theme_path().to_owned();
    export_error(&tray, menu::Menu::new(sender), error, cache).unwrap();
    let client = bus.connect();
    let item = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        ITEM_PATH,
        ITEM_INTERFACE,
    )
    .unwrap();
    assert_eq!(
        item.get_property::<String>("IconName").unwrap(),
        Icon::Error.name()
    );
    assert_eq!(
        item.get_property::<String>("IconThemePath").unwrap(),
        directory
    );
    let tooltip: (String, Pixmaps, String, String) = item.get_property("ToolTip").unwrap();
    assert_eq!(tooltip.0, Icon::Error.name());
    assert_eq!(tooltip.3, error);
    assert_eq!(
        item.get_property::<ObjectPath<'_>>("Menu")
            .unwrap()
            .as_str(),
        MENU_PATH
    );
}

struct Notifications(mpsc::Sender<(String, String)>);

#[test]
fn menu_requests_shutdown_and_error_mode_receives_the_same_reasons() {
    let (sender, events) = InputEvents::new();
    let menu = menu::Menu::new(sender);
    (menu.restart)().unwrap();
    assert_eq!(
        wait_for_shutdown(&events, Instant::now() + TEST_TIMEOUT).unwrap(),
        Some(ShutdownReason::Restart)
    );
    (menu.stop)().unwrap();
    assert_eq!(
        wait_for_shutdown(&events, Instant::now() + TEST_TIMEOUT).unwrap(),
        Some(ShutdownReason::Stop)
    );
}

fn click(menu: &Proxy<'_>, id: i32) {
    menu.call::<_, _, ()>("Event", &(id, "clicked", Value::from(0_i32), 0_u32))
        .unwrap();
}

fn menu_property<T: TryFrom<OwnedValue>>(menu: &Proxy<'_>, id: i32, name: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    let value: OwnedValue = menu.call("GetProperty", &(id, name)).unwrap();
    T::try_from(value).unwrap()
}

#[test]
fn runtime_menu_exports_log_levels_in_a_submenu() {
    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let (sender, _events) = InputEvents::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(
        &path,
        format!("{RUNTIME_CONFIG}general.log_level = 'debug'\n"),
    )
    .unwrap();
    export_runtime_menu(&tray, sender, &path, false, || Ok(2));
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();

    let find_submenu = |depth: i32| {
        let (_, layout): (u32, menu::Layout) = menu
            .call("GetLayout", &(0_i32, depth, Vec::<String>::new()))
            .unwrap();
        layout
            .2
            .into_iter()
            .map(|child| menu::Layout::try_from(child).unwrap())
            .find(|(_, properties, _)| {
                properties
                    .get("label")
                    .and_then(|label| <&str>::try_from(label).ok())
                    == Some("Log level")
            })
            .unwrap()
    };
    let (submenu_id, properties, children) = find_submenu(1);
    assert_eq!(
        <&str>::try_from(&properties["children-display"]).unwrap(),
        "submenu"
    );
    assert!(children.is_empty());
    assert_eq!(find_submenu(-1).2.len(), 6);

    let (_, submenu): (u32, menu::Layout) = menu
        .call("GetLayout", &(submenu_id, 1_i32, Vec::<String>::new()))
        .unwrap();
    let levels: Vec<_> = submenu
        .2
        .into_iter()
        .map(|child| {
            let (_, mut properties, children) = menu::Layout::try_from(child).unwrap();
            assert!(children.is_empty());
            assert_eq!(
                <&str>::try_from(&properties["toggle-type"]).unwrap(),
                "radio"
            );
            (
                String::try_from(properties.remove("label").unwrap()).unwrap(),
                i32::try_from(&properties["toggle-state"]).unwrap(),
            )
        })
        .collect();
    assert_eq!(
        levels
            .iter()
            .map(|(name, state)| (name.as_str(), *state))
            .collect::<Vec<_>>(),
        [
            ("off", 0),
            ("error", 0),
            ("warn", 0),
            ("info", 0),
            ("debug", 1),
            ("trace", 0)
        ]
    );
}

const RUNTIME_CONFIG: &str =
    "hotkeys.switch_key = 'KEY_PAUSE'\ngeneral.auto_switch_sound = false\n";

#[test]
fn edit_hotkeys_menu_displays_assignments_and_requests_recording_for_each_row() {
    use crate::hotkeys::HotkeyField;

    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let (input, _events) = InputEvents::new();
    let (sender, events) = TrayEvents::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, "hotkeys.switch_key = 'KEY_F12'").unwrap();
    export_runtime_menu_with_events(&tray, input, sender, &path, false, || Ok(2));
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    let (_, root): (u32, menu::Layout) = menu
        .call("GetLayout", &(0_i32, 2_i32, Vec::<String>::new()))
        .unwrap();
    let children = |layout: menu::Layout| {
        layout
            .2
            .into_iter()
            .map(|child| menu::Layout::try_from(child).unwrap())
            .collect::<Vec<_>>()
    };
    let root = children(root);
    let label = |item: &menu::Layout| String::try_from(item.1["label"].clone()).unwrap();
    let [log_level, separator, hotkeys, reload, quit] = &root[root.len() - 5..] else {
        panic!("Expected five menu items");
    };
    assert_eq!(label(log_level), "Log level");
    assert_eq!(<&str>::try_from(&separator.1["type"]).unwrap(), "separator");
    assert_eq!(label(hotkeys), "Edit hotkeys");
    assert_eq!(label(reload), "Reload");
    assert_eq!(label(quit), "Quit");
    let (_, hotkeys): (u32, menu::Layout) = menu
        .call("GetLayout", &(hotkeys.0, 1_i32, Vec::<String>::new()))
        .unwrap();
    let rows = children(hotkeys);
    assert_eq!(
        rows.iter().map(label).collect::<Vec<_>>(),
        [
            "Switch\tF12",
            "Teach modifier\tShift",
            "Pause/unpause\tAlt+Pause",
        ]
    );
    for (row, expected) in rows.iter().zip([
        HotkeyField::Switch,
        HotkeyField::Teach,
        HotkeyField::AutoSwitch,
    ]) {
        assert!(!row.1.contains_key("shortcut"));
        let before = Instant::now();
        click(&menu, row.0);
        assert!(matches!(
            events.recv_timeout(TEST_TIMEOUT),
            Ok(TrayEvent::RecordHotkey(field, at)) if field == expected && at >= before
        ));
    }
}

#[derive(Debug, PartialEq, Eq)]
struct RecordingNotice {
    id: u32,
    replaces: u32,
    icon: String,
    title: String,
    body: String,
    timeout: i32,
}

struct RecordingNotifications {
    next_id: AtomicUsize,
    notices: mpsc::Sender<RecordingNotice>,
    closed: mpsc::Sender<u32>,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl RecordingNotifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _app_name: &str,
        replaces_id: u32,
        icon: String,
        title: String,
        body: String,
        _actions: Vec<String>,
        _hints: HashMap<String, OwnedValue>,
        timeout: i32,
    ) -> u32 {
        let id = if replaces_id == 0 {
            self.next_id.fetch_add(1, Ordering::Relaxed) as u32
        } else {
            replaces_id
        };
        self.notices
            .send(RecordingNotice {
                id,
                replaces: replaces_id,
                icon,
                title,
                body,
                timeout,
            })
            .unwrap();
        id
    }

    fn close_notification(&self, id: u32) {
        self.closed.send(id).unwrap();
    }
}

struct RecordingTest {
    _bus: TestBus,
    tray: Connection,
    notifications: Connection,
    _directory: tempfile::TempDir,
    path: std::path::PathBuf,
    menu: menu::Menu,
    input_events: InputEvents,
    tray_events: mpsc::Receiver<TrayEvent>,
    notices: mpsc::Receiver<RecordingNotice>,
    closed: mpsc::Receiver<u32>,
}

impl RecordingTest {
    fn new() -> Self {
        let bus = TestBus::start();
        let tray = bus.connect();
        let notifications = bus.connect();
        let (notice, notices) = mpsc::channel();
        let (close, closed) = mpsc::channel();
        notifications
            .object_server()
            .at(
                NOTIFICATIONS_PATH,
                RecordingNotifications {
                    next_id: AtomicUsize::new(1),
                    notices: notice,
                    closed: close,
                },
            )
            .unwrap();
        notifications.request_name(NOTIFICATIONS).unwrap();
        let (input, input_events) = InputEvents::new();
        let (sender, tray_events) = TrayEvents::new();
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("config.toml");
        fs::write(&path, RUNTIME_CONFIG).unwrap();
        export_runtime_menu_with_events(&tray, input, sender, &path, true, || Ok(2));
        let exported = tray
            .object_server()
            .interface::<_, menu::Menu>(MENU_PATH)
            .unwrap();
        let menu = exported.get().clone();
        Self {
            _bus: bus,
            tray,
            notifications,
            _directory: directory,
            path,
            menu,
            input_events,
            tray_events,
            notices,
            closed,
        }
    }

    fn notice(&self) -> RecordingNotice {
        self.notices.recv_timeout(TEST_TIMEOUT).unwrap()
    }

    fn start(
        &self,
        editor: &mut hotkey_editor::HotkeyEditor<'_>,
        field: HotkeyField,
    ) -> (RecordingRequest, RecordingNotice) {
        let request = RecordingRequest::new(field, Instant::now());
        editor.start(request).unwrap();
        assert!(matches!(
            self.input_events.wait(Some(Instant::now() + TEST_TIMEOUT)).unwrap(),
            Some(InputEventMessage::StartHotkeyRecording(actual)) if actual == request
        ));
        let notice = self.notice();
        assert_eq!(notice.replaces, 0);
        assert_eq!(notice.timeout, 0);
        (request, notice)
    }

    fn dismiss(&self, editor: &mut hotkey_editor::HotkeyEditor<'_>, id: u32) {
        self.notifications
            .emit_signal(
                None::<&str>,
                NOTIFICATIONS_PATH,
                NOTIFICATIONS,
                "NotificationClosed",
                &(id, 2_u32),
            )
            .unwrap();
        let TrayEvent::RecordingNotificationClosed(request, closed_id) =
            self.tray_events.recv_timeout(TEST_TIMEOUT).unwrap()
        else {
            panic!("Expected a notification close event");
        };
        assert_eq!(closed_id, id);
        editor.dismissed(request, closed_id);
    }
}

#[test]
fn recording_replaces_one_notification_for_preview_success_failure_and_conflict() {
    let test = RecordingTest::new();
    let mut editor = hotkey_editor::HotkeyEditor::new(&test.tray, &test.menu);
    let (request, start) = test.start(&mut editor, HotkeyField::Switch);
    assert_eq!(start.title, "Switch");
    assert!(start.body.is_empty());
    editor.update(request, RecordingUpdate::Started).unwrap();
    let prompt = test.notice();
    assert_eq!(prompt.replaces, start.id);
    assert_eq!(
        prompt.body,
        "<b>Press a key or shortcut…</b>\nEsc to cancel"
    );
    editor
        .update(request, RecordingUpdate::Preview("Ctrl".parse().unwrap()))
        .unwrap();
    let preview = test.notice();
    assert_eq!(preview.replaces, start.id);
    assert_eq!(preview.timeout, 0);
    assert_eq!(
        preview.body,
        "<b>Ctrl</b>\nRelease to save or press another key · Esc to cancel"
    );

    editor
        .update(
            request,
            RecordingUpdate::Applied("Ctrl+KEY_F9".parse().unwrap()),
        )
        .unwrap();
    let saved = test.notice();
    assert_eq!(saved.id, start.id);
    assert_eq!(saved.replaces, start.id);
    assert_eq!(saved.icon, start.icon);
    assert_eq!(saved.title, start.title);
    assert_eq!(saved.body, "<b>Ctrl+F9</b>\n✓ Saved");
    assert_eq!(saved.timeout, 3000);

    let (request, start) = test.start(&mut editor, HotkeyField::Teach);
    assert_eq!(start.title, "Teach modifier");
    editor
        .update(request, RecordingUpdate::ReleaseKeys)
        .unwrap();
    let release = test.notice();
    assert_eq!(release.replaces, start.id);
    assert_eq!(release.timeout, 0);
    assert_eq!(release.body, "Please release all keys");
    editor.update(request, RecordingUpdate::Started).unwrap();
    let prompt = test.notice();
    assert_eq!(prompt.replaces, start.id);
    assert_eq!(prompt.body, "<b>Press modifiers…</b>\nEsc to cancel");
    editor
        .update(
            request,
            RecordingUpdate::Preview("Alt+Shift".parse().unwrap()),
        )
        .unwrap();
    let preview = test.notice();
    assert_eq!(preview.replaces, start.id);
    assert_eq!(
        preview.body,
        "<b>Alt+Shift</b>\nRelease to save · Esc to cancel"
    );
    editor
        .update(request, RecordingUpdate::ModifiersOnly)
        .unwrap();
    let warning = test.notice();
    assert_eq!(warning.replaces, start.id);
    assert_eq!(
        warning.body,
        "<b>Only Ctrl, Alt, Shift, and Meta are allowed</b>\nEsc to cancel"
    );
    editor
        .update(request, RecordingUpdate::AwaitingModifiers)
        .unwrap();
    let restored = test.notice();
    assert_eq!(restored.replaces, start.id);
    assert_eq!(restored.body, prompt.body);
    fs::write(&test.path, "invalid TOML").unwrap();
    editor
        .update(
            request,
            RecordingUpdate::Applied("Alt+Shift".parse().unwrap()),
        )
        .unwrap();
    let failed = test.notice();
    assert_eq!(failed.replaces, start.id);
    assert_eq!(
        failed.body,
        "<b>Alt+Shift</b>\nApplied for this session · Save failed"
    );

    let (request, start) = test.start(&mut editor, HotkeyField::AutoSwitch);
    assert_eq!(start.title, "Pause/unpause");
    editor
        .update(
            request,
            RecordingUpdate::Conflict("Assignment conflicts with Switch".into()),
        )
        .unwrap();
    let conflict = test.notice();
    assert_eq!(conflict.replaces, start.id);
    assert_eq!(conflict.body, "Assignment conflicts with Switch");
}

#[test]
fn recording_cancellation_replaces_the_notification_for_three_seconds() {
    let test = RecordingTest::new();
    let mut editor = hotkey_editor::HotkeyEditor::new(&test.tray, &test.menu);
    for (update, expected) in [
        (RecordingUpdate::CancelledByUser, "Cancelled"),
        (RecordingUpdate::TimedOut, "Cancelled due to inactivity"),
        (RecordingUpdate::GrabFailed, "Could not grab keyboard"),
    ] {
        let (request, initial) = test.start(&mut editor, HotkeyField::Switch);
        editor.update(request, update).unwrap();
        let result = test.notice();
        assert_eq!(result.replaces, initial.id);
        assert_eq!(result.body, expected);
        assert_eq!(result.timeout, 3000);
    }
}

#[test]
fn keyboard_monitoring_failure_uses_a_separate_notification() {
    let test = RecordingTest::new();
    let mut editor = hotkey_editor::HotkeyEditor::new(&test.tray, &test.menu);
    for (update, expected) in [
        (
            RecordingUpdate::Applied("KEY_F9".parse().unwrap()),
            "<b>F9</b>\n✓ Saved",
        ),
        (RecordingUpdate::CancelledByUser, "Cancelled"),
        (RecordingUpdate::GrabFailed, "Could not grab keyboard"),
    ] {
        let (request, initial) = test.start(&mut editor, HotkeyField::Switch);
        editor.update(request, update).unwrap();
        let result = test.notice();
        assert_eq!(result.replaces, initial.id);
        assert_eq!(result.body, expected);

        notify_keyboard_monitoring_failure(&test.tray).unwrap();
        let monitoring = test.notice();
        assert_eq!(monitoring.replaces, 0);
        assert_ne!(monitoring.id, initial.id);
        assert_eq!(monitoring.body, "Could not resume keyboard monitoring");
        assert_eq!(
            crate::config::load_from(&test.path)
                .unwrap()
                .0
                .hotkeys()
                .switch,
            "KEY_F9".parse().unwrap()
        );
    }
}

#[test]
fn closing_notifications_cancels_only_the_active_recording() {
    let test = RecordingTest::new();
    let mut editor = hotkey_editor::HotkeyEditor::new(&test.tray, &test.menu);
    let (previous, initial) = test.start(&mut editor, HotkeyField::Switch);
    editor.update(previous, RecordingUpdate::Cancelled).unwrap();
    assert_eq!(test.closed.recv_timeout(TEST_TIMEOUT).unwrap(), initial.id);

    let (current, current_notice) = test.start(&mut editor, HotkeyField::Teach);
    editor.dismissed(previous, initial.id);
    test.dismiss(&mut editor, initial.id);
    test.notifications
        .emit_signal(
            None::<&str>,
            NOTIFICATIONS_PATH,
            NOTIFICATIONS,
            "NotificationClosed",
            &(current_notice.id, 3_u32),
        )
        .unwrap();
    assert!(test.input_events.available().unwrap().is_none());
    test.dismiss(&mut editor, current_notice.id);
    assert!(matches!(
        test.input_events.wait(Some(Instant::now() + TEST_TIMEOUT)).unwrap(),
        Some(InputEventMessage::CancelHotkeyRecording(request)) if request == current
    ));
    editor.update(current, RecordingUpdate::Cancelled).unwrap();
    assert!(test.closed.try_recv().is_err());
}

fn export_runtime_menu(
    tray: &Connection,
    sender: InputEventSender,
    path: &Path,
    is_dictionary_pair_loaded: bool,
    layout_count: impl Fn() -> io::Result<usize> + Send + Sync + 'static,
) -> RuntimeSettings {
    export_runtime_menu_with_events(
        tray,
        sender,
        TrayEvents::new().0,
        path,
        is_dictionary_pair_loaded,
        layout_count,
    )
}

fn export_runtime_menu_with_events(
    tray: &Connection,
    sender: InputEventSender,
    tray_events: TrayEvents,
    path: &Path,
    is_dictionary_pair_loaded: bool,
    layout_count: impl Fn() -> io::Result<usize> + Send + Sync + 'static,
) -> RuntimeSettings {
    let (config, file) = crate::config::load_from(path).unwrap();
    let settings = RuntimeSettings::from(&config);
    let runtime = menu::RuntimeMenu::new(
        sender.clone(),
        tray_events,
        &config,
        file,
        is_dictionary_pair_loaded,
        layout_count,
        || {
            Ok(["us", "ru"]
                .map(|name| crate::layout::Layout::new(name, "", "", ""))
                .to_vec())
        },
    );
    let mut exported_menu = menu::Menu::new(sender);
    exported_menu.runtime = Some(Arc::new(runtime));
    exported_menu.refresh();
    let cache = IconCache::in_directory(path.parent().unwrap());
    export(
        tray,
        exported_menu,
        Item {
            error: None,
            cache,
            icon: Icon::Light,
        },
    )
    .unwrap();
    settings
}

fn start_input(
    events: InputEvents,
    settings: RuntimeSettings,
) -> thread::JoinHandle<ShutdownReason> {
    thread::spawn(move || {
        crate::input::tests::run_runtime_settings(
            events,
            settings,
            crate::sound::Sound::test_channel().0,
            TrayEvents::new().0,
        )
    })
}

#[test]
fn runtime_menu_applies_toggles_and_checks_layout_count_again_on_click() {
    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let (sender, events) = InputEvents::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, RUNTIME_CONFIG).unwrap();
    let count = Arc::new(AtomicUsize::new(2));
    let settings = export_runtime_menu(&tray, sender, &path, true, {
        let count = count.clone();
        move || Ok(count.load(Ordering::Relaxed))
    });
    let input = start_input(events, settings);
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    assert!(menu_property::<bool>(&menu, 3, "enabled"));
    assert_eq!(menu_property::<String>(&menu, 3, "label"), "Auto-switch");
    let mut updates = menu.receive_signal("ItemsPropertiesUpdated").unwrap();
    count.store(3, Ordering::Relaxed);
    click(&menu, 3);
    let update = updates.next().unwrap();
    type MenuUpdates = (
        Vec<(i32, HashMap<String, OwnedValue>)>,
        Vec<(i32, Vec<String>)>,
    );
    let (updated, removed): MenuUpdates = update.body().deserialize().unwrap();
    assert_eq!(updated[0].0, 3);
    assert!(!bool::try_from(&updated[0].1["enabled"]).unwrap());
    assert!(removed.is_empty());
    assert!(!menu_property::<bool>(&menu, 3, "enabled"));
    assert_eq!(menu_property::<i32>(&menu, 3, "toggle-state"), 0);
    assert_eq!(
        menu_property::<String>(&menu, 3, "label"),
        "Auto-switch (requires at most two KDE layouts)"
    );

    count.store(2, Ordering::Relaxed);
    assert!(menu.call::<_, _, bool>("AboutToShow", &(0_i32,)).unwrap());
    click(&menu, 3);
    assert_eq!(menu_property::<i32>(&menu, 3, "toggle-state"), 1);
    for id in [4, 5, 6] {
        assert_eq!(
            menu_property::<String>(&menu, id, "toggle-type"),
            "checkmark"
        );
        assert_eq!(menu_property::<i32>(&menu, id, "toggle-state"), 0);
        click(&menu, id);
        assert_eq!(menu_property::<i32>(&menu, id, "toggle-state"), 1);
    }

    count.store(3, Ordering::Relaxed);
    assert!(!menu.call::<_, _, bool>("AboutToShow", &(0_i32,)).unwrap());
    assert!(menu_property::<bool>(&menu, 3, "enabled"));
    assert_eq!(menu_property::<i32>(&menu, 3, "toggle-state"), 1);
    click(&menu, 3);
    assert!(!menu_property::<bool>(&menu, 3, "enabled"));
    assert_eq!(menu_property::<i32>(&menu, 3, "toggle-state"), 0);
    click(&menu, 2);
    assert_eq!(input.join().unwrap(), ShutdownReason::Stop);
}

fn send_pause_hotkey(sender: &InputEventSender) {
    use evdev::{EventType, InputEvent, KeyCode as K};

    for (key, value) in [
        (K::KEY_LEFTALT, 1),
        (K::KEY_PAUSE, 1),
        (K::KEY_PAUSE, 0),
        (K::KEY_LEFTALT, 0),
    ] {
        assert!(sender.send(InputEventMessage::Keyboard(
            crate::input_events::KeyboardId::initial(0),
            InputEvent::new(EventType::KEY.0, key.0, value),
        )));
    }
}

#[test]
fn manual_pause_menu_tracks_hotkey_click_reconnect_and_reload() {
    use crate::sound::{Signal, Sound};
    use menu::MANUAL_PAUSE_ID;

    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    let original =
        format!("{RUNTIME_CONFIG}general.pattern_switch = true\ngeneral.auto_switch = true\n");
    fs::write(&path, &original).unwrap();
    let (sender, events) = InputEvents::new();
    let (tray_events, changes) = TrayEvents::new();
    let settings = export_runtime_menu_with_events(
        &tray,
        sender.clone(),
        tray_events.clone(),
        &path,
        true,
        || Ok(2),
    );
    let (sound, signals) = Sound::test_channel();
    let runtime_sound = sound.clone();
    let input = thread::spawn(move || {
        crate::input::tests::run_runtime_settings(events, settings, runtime_sound, tray_events)
    });
    let connect_menu = |tray: &Connection| {
        Proxy::new_owned(
            client.clone(),
            tray.unique_name().unwrap().to_string(),
            MENU_PATH,
            MENU_INTERFACE,
        )
        .unwrap()
    };
    let click_silently = |menu: &Proxy<'_>, id| {
        click(menu, id);
        assert!(signals.try_recv().is_err());
    };
    let menu = connect_menu(&tray);
    let assert_pause = |menu: &Proxy<'_>, is_paused: bool| {
        assert_eq!(
            menu_property::<i32>(menu, MANUAL_PAUSE_ID, "toggle-state"),
            i32::from(is_paused)
        );
        for id in [3, 4] {
            assert_eq!(menu_property::<bool>(menu, id, "enabled"), !is_paused);
            assert_eq!(menu_property::<i32>(menu, id, "toggle-state"), 1);
        }
    };
    assert!(sender.send(InputEventMessage::MouseMoved(Instant::now())));
    let exported = tray
        .object_server()
        .interface::<_, menu::Menu>(MENU_PATH)
        .unwrap()
        .get()
        .clone();
    exported.refresh_manual_pause().unwrap();
    assert_pause(&menu, false);
    assert!(signals.try_recv().is_err());

    send_pause_hotkey(&sender);
    assert!(matches!(
        changes.recv_timeout(TEST_TIMEOUT),
        Ok(TrayEvent::ManualPauseChanged)
    ));
    assert_eq!(signals.try_recv().unwrap(), Signal::AutoSwitchDisabled);
    for id in [3, 4] {
        assert!(menu_property::<bool>(&menu, id, "enabled"));
        click_silently(&menu, id);
        assert_eq!(menu_property::<i32>(&menu, id, "toggle-state"), 1);
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    let mut updates = menu.receive_signal("ItemsPropertiesUpdated").unwrap();
    menu::Menu::publish_manual_pause(&tray).unwrap();
    let update = updates.next().unwrap();
    type Updates = (Vec<(i32, menu::Properties)>, Vec<(i32, Vec<String>)>);
    let (updated, _): Updates = update.body().deserialize().unwrap();
    assert_eq!(
        updated.iter().map(|(id, _)| *id).collect::<Vec<_>>(),
        [3, 4, MANUAL_PAUSE_ID]
    );
    assert_pause(&menu, true);
    click_silently(&menu, MANUAL_PAUSE_ID);
    assert_pause(&menu, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    click_silently(&menu, MANUAL_PAUSE_ID);
    assert_pause(&menu, true);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);

    // Change Input while the tray has not processed the hotkey notification.
    send_pause_hotkey(&sender);
    assert!(matches!(
        changes.recv_timeout(TEST_TIMEOUT),
        Ok(TrayEvent::ManualPauseChanged)
    ));
    assert_eq!(signals.try_recv().unwrap(), Signal::AutoSwitchEnabled);
    let reconnected = bus.connect();
    export_runtime(&reconnected, &exported, bus.icon_cache(), Icon::Light).unwrap();
    let menu = connect_menu(&reconnected);
    assert_pause(&menu, false);
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    for id in [3, 4] {
        click_silently(&menu, id);
    }
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{RUNTIME_CONFIG}general.pattern_switch = false\ngeneral.auto_switch = false\n")
    );
    for id in [3, 4] {
        click_silently(&menu, id);
    }
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
    click_silently(&menu, MANUAL_PAUSE_ID);
    click(&menu, 1);
    assert_eq!(input.join().unwrap(), ShutdownReason::Restart);

    let reloaded = bus.connect();
    let (sender, events) = InputEvents::new();
    let settings = export_runtime_menu(&reloaded, sender, &path, true, || Ok(2));
    let input = thread::spawn(move || {
        crate::input::tests::run_runtime_settings(events, settings, sound, TrayEvents::new().0)
    });
    menu::Menu::publish_manual_pause(&reloaded).unwrap();
    let menu = connect_menu(&reloaded);
    assert_pause(&menu, false);
    assert!(signals.try_recv().is_err());
    click(&menu, 2);
    assert_eq!(input.join().unwrap(), ShutdownReason::Stop);
}

#[test]
fn saving_hotkeys_reloads_successes_and_keeps_failed_changes_for_the_session() {
    use crate::hotkeys::HotkeyField;

    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let (sender, _events) = InputEvents::new();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, RUNTIME_CONFIG).unwrap();
    export_runtime_menu(&tray, sender, &path, true, || Ok(2));
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    let exported = tray
        .object_server()
        .interface::<_, menu::Menu>(MENU_PATH)
        .unwrap();
    let exported = exported.get().clone();
    let saved = "Ctrl+KEY_ESC".parse().unwrap();
    assert!(exported.save_hotkey(&tray, HotkeyField::Switch, saved));
    assert_eq!(
        crate::config::load_from(&path).unwrap().0.hotkeys().switch,
        saved
    );

    fs::write(&path, "invalid TOML").unwrap();
    assert!(!exported.save_hotkey(&tray, HotkeyField::Switch, "KEY_F9".parse().unwrap()));
    assert_eq!(menu_property::<String>(&menu, 20, "label"), "Switch\tF9");
    assert_eq!(fs::read_to_string(&path).unwrap(), "invalid TOML");

    fs::remove_file(&path).unwrap();
    assert!(exported.save_hotkey(&tray, HotkeyField::Teach, "Meta".parse().unwrap()));
    assert_eq!(
        crate::config::load_from(&path).unwrap().0.hotkeys().switch,
        saved
    );
    assert_eq!(menu_property::<String>(&menu, 20, "label"), "Switch\tF9");
}

#[test]
fn reassigning_manual_pause_updates_both_labels_through_save_and_reload() {
    use crate::hotkeys::HotkeyField;

    let bus = TestBus::start();
    let client = bus.connect();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    for is_pair_loaded in [true, false] {
        fs::write(&path, RUNTIME_CONFIG).unwrap();
        let tray = bus.connect();
        let (sender, _events) = InputEvents::new();
        export_runtime_menu(&tray, sender, &path, is_pair_loaded, || Ok(2));
        let menu = Proxy::new(
            &client,
            tray.unique_name().unwrap().as_str(),
            MENU_PATH,
            MENU_INTERFACE,
        )
        .unwrap();
        let mut updates = menu.receive_signal("ItemsPropertiesUpdated").unwrap();
        let exported = tray
            .object_server()
            .interface::<_, menu::Menu>(MENU_PATH)
            .unwrap()
            .get()
            .clone();
        if !is_pair_loaded {
            fs::write(&path, "invalid TOML").unwrap();
        }
        let hotkey = "Ctrl+KEY_F9".parse().unwrap();
        assert_eq!(
            exported.save_hotkey(&tray, HotkeyField::AutoSwitch, hotkey),
            is_pair_loaded
        );

        let update = updates.next().unwrap();
        type MenuUpdates = (Vec<(i32, menu::Properties)>, Vec<(i32, Vec<String>)>);
        let (updated, removed): MenuUpdates = update.body().deserialize().unwrap();
        assert!(removed.is_empty());
        assert_eq!(updated.len(), 2);
        for ((id, properties), (expected_id, label)) in updated.into_iter().zip([
            (22, "Pause/unpause\tCtrl+F9"),
            (menu::MANUAL_PAUSE_ID, "Pause/unpause\tCtrl+F9"),
        ]) {
            assert_eq!(id, expected_id);
            assert_eq!(<&str>::try_from(&properties["label"]).unwrap(), label);
            assert_eq!(menu_property::<String>(&menu, id, "label"), label);
        }
        if is_pair_loaded {
            assert_eq!(
                crate::config::load_from(&path)
                    .unwrap()
                    .0
                    .hotkeys()
                    .auto_switch,
                hotkey
            );
        } else {
            assert_eq!(fs::read_to_string(&path).unwrap(), "invalid TOML");
            fs::write(&path, RUNTIME_CONFIG).unwrap();
        }
        let reloaded = bus.connect();
        let (sender, _events) = InputEvents::new();
        export_runtime_menu(&reloaded, sender, &path, is_pair_loaded, || Ok(2));
        let menu = Proxy::new(
            &client,
            reloaded.unique_name().unwrap().as_str(),
            MENU_PATH,
            MENU_INTERFACE,
        )
        .unwrap();
        let expected_label = if is_pair_loaded {
            "Pause/unpause\tCtrl+F9"
        } else {
            "Pause/unpause\tAlt+Pause"
        };
        for id in [22, menu::MANUAL_PAUSE_ID] {
            assert_eq!(menu_property::<String>(&menu, id, "label"), expected_label);
        }
        assert_eq!(menu_property::<String>(&menu, 3, "label"), "Auto-switch");
    }
}

#[test]
fn runtime_menu_requires_loaded_dictionaries_until_reload() {
    let bus = TestBus::start();
    let client = bus.connect();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, RUNTIME_CONFIG).unwrap();

    for is_pair_configured in [false, true] {
        let (config, _) = crate::config::load_from(&path).unwrap();
        let dictionaries = crate::dictionary::DictionaryAutoSwitch::load_with_progress(
            &config,
            directory.path(),
            &["us", "ru"],
            |name| Ok(Arc::new(crate::layout::Layout::new(name, "", "", ""))),
            None,
        )
        .unwrap();
        let tray = bus.connect();
        let (sender, events) = InputEvents::new();
        let settings =
            export_runtime_menu(&tray, sender, &path, dictionaries.is_pair_loaded(), || {
                Ok(2)
            });
        let input = start_input(events, settings);
        let menu = Proxy::new(
            &client,
            tray.unique_name().unwrap().as_str(),
            MENU_PATH,
            MENU_INTERFACE,
        )
        .unwrap();
        assert!(menu_property::<bool>(&menu, 3, "enabled"));
        let expected_label = if is_pair_configured {
            "Pause/unpause\tCtrl+F9"
        } else {
            "Pause/unpause\tAlt+Pause"
        };
        assert_eq!(
            menu_property::<String>(&menu, menu::MANUAL_PAUSE_ID, "label"),
            expected_label
        );
        assert_eq!(menu_property::<String>(&menu, 3, "label"), "Auto-switch");
        click(&menu, 3);
        if is_pair_configured {
            assert_eq!(menu_property::<i32>(&menu, 3, "toggle-state"), 1);
            click(&menu, 2);
            assert_eq!(input.join().unwrap(), ShutdownReason::Stop);
        } else {
            click(&menu, menu::MANUAL_PAUSE_ID);
            assert_eq!(
                menu_property::<i32>(&menu, menu::MANUAL_PAUSE_ID, "toggle-state"),
                1
            );
            assert!(menu_property::<bool>(&menu, 3, "enabled"));
            assert_eq!(
                menu_property::<String>(&menu, 3, "children-display"),
                "submenu"
            );
            assert!(
                menu.call::<_, _, OwnedValue>("GetProperty", &(3, "toggle-state"))
                    .is_err()
            );
            fs::write(directory.path().join("words.txt"), "apple 1\n").unwrap();
            fs::write(
                &path,
                format!(
                    "{RUNTIME_CONFIG}hotkeys.auto_switch_hotkey = 'Ctrl+KEY_F9'\n\
                     [[dict]]\ntarget = 'us'\nfile = 'words.txt'\n\
                     [[dict]]\ntarget = 'ru'\nfile = 'words.txt'\n"
                ),
            )
            .unwrap();
            click(&menu, 1);
            assert_eq!(input.join().unwrap(), ShutdownReason::Restart);
        }
    }
}

#[test]
fn sounds_submenu_lists_and_saves_independent_flags_without_playing_sound() {
    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, "hotkeys.switch_key = 'KEY_PAUSE'\n").unwrap();
    let (sender, events) = InputEvents::new();
    let settings = export_runtime_menu(&tray, sender, &path, true, || Ok(2));
    let (sound, signals) = crate::sound::Sound::test_channel();
    let input = thread::spawn(move || {
        crate::input::tests::run_runtime_settings(events, settings, sound, TrayEvents::new().0)
    });
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    let (_, root): (u32, menu::Layout) = menu
        .call("GetLayout", &(0_i32, 2_i32, Vec::<String>::new()))
        .unwrap();
    let children = |layout: &menu::Layout| {
        layout
            .2
            .iter()
            .map(|child| menu::Layout::try_from(child.clone()).unwrap())
            .collect::<Vec<_>>()
    };
    let rows = children(&root);
    let label = |item: &menu::Layout| String::try_from(item.1["label"].clone()).unwrap();
    assert_eq!(label(&rows[0]), "Auto-switch");
    assert_eq!(label(&rows[1]), "Pattern switch");
    assert_eq!(label(&rows[2]), "Pause/unpause\tAlt+Pause");
    assert_eq!(label(&rows[3]), "Sounds");
    assert_eq!(label(&rows[4]), "Log level");
    let sounds = children(&rows[3]);
    assert_eq!(
        sounds.iter().map(label).collect::<Vec<_>>(),
        [
            "Manual switch sound",
            "Auto-switch sound",
            "Auto-switch toggle sound"
        ]
    );
    assert!(
        sounds
            .iter()
            .all(|sound| !rows.iter().any(|row| row.0 == sound.0))
    );

    let mut expected = [false, true, true];
    for (index, sound) in sounds.into_iter().enumerate() {
        assert_eq!(
            menu_property::<String>(&menu, sound.0, "toggle-type"),
            "checkmark"
        );
        assert_eq!(
            menu_property::<i32>(&menu, sound.0, "toggle-state"),
            i32::from(expected[index])
        );
        click(&menu, sound.0);
        expected[index] = !expected[index];
        assert_eq!(
            menu_property::<i32>(&menu, sound.0, "toggle-state"),
            i32::from(expected[index])
        );
        let general = crate::config::load_from(&path).unwrap().0.general;
        assert_eq!(
            [
                general.manual_switch_sound,
                general.auto_switch_sound,
                general.auto_switch_toggle_sound
            ],
            expected
        );
        assert!(signals.try_recv().is_err());
    }
    click(&menu, 3);
    assert_eq!(menu_property::<i32>(&menu, 3, "toggle-state"), 1);
    assert!(signals.try_recv().is_err());
    click(&menu, 1);
    assert_eq!(input.join().unwrap(), ShutdownReason::Restart);
    assert!(signals.try_recv().is_err());
}

#[test]
fn runtime_menu_saves_immediately_and_reload_reads_saved_settings() {
    let bus = TestBus::start();
    let client = bus.connect();
    let server = bus.connect();
    let (notifications, received) = mpsc::channel();
    server
        .object_server()
        .at(NOTIFICATIONS_PATH, Notifications(notifications))
        .unwrap();
    server.request_name(NOTIFICATIONS).unwrap();

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, RUNTIME_CONFIG).unwrap();
    for (is_selected, command) in [(false, 1), (true, 2)] {
        let (sender, events) = InputEvents::new();
        let tray = bus.connect();
        let settings = export_runtime_menu(&tray, sender, &path, false, || Ok(2));
        let input = start_input(events, settings);
        let menu = Proxy::new(
            &client,
            tray.unique_name().unwrap().as_str(),
            MENU_PATH,
            MENU_INTERFACE,
        )
        .unwrap();
        assert_eq!(
            menu_property::<i32>(&menu, 4, "toggle-state"),
            i32::from(is_selected)
        );
        if !is_selected {
            click(&menu, 4);
            assert!(
                fs::read_to_string(&path)
                    .unwrap()
                    .contains("general.pattern_switch = true")
            );
            assert_eq!(menu_property::<String>(&menu, 7, "type"), "separator");
        }
        click(&menu, command);
        let expected = if command == 2 {
            ShutdownReason::Stop
        } else {
            ShutdownReason::Restart
        };
        assert_eq!(input.join().unwrap(), expected);
    }
    assert!(received.try_recv().is_err());
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        assert_eq!(app_name, APP_TITLE);
        assert_eq!(replaces_id, 0);
        assert!(app_icon.ends_with(".svg"));
        assert!(actions.is_empty());
        assert!(hints.is_empty());
        assert_eq!(expire_timeout, DEFAULT_NOTIFICATION_TIMEOUT);
        self.0.send((summary.into(), body.into())).unwrap();
        1
    }
}

#[test]
fn sends_warning_and_reports_failed_reload_as_notification() {
    let bus = TestBus::start();
    let server = bus.connect();
    let (sent, received) = mpsc::channel();
    server
        .object_server()
        .at(NOTIFICATIONS_PATH, Notifications(sent))
        .unwrap();
    server.request_name(NOTIFICATIONS).unwrap();
    let tray = bus.connect();
    bus.export(
        &tray,
        menu::Menu {
            restart: Arc::new(|| Err(io::Error::other("Permission denied"))),
            stop: Arc::new(|| Ok(())),
            runtime: None,
            icon_theme_path: String::new(),
        },
    );
    notify(&tray, "Configuration warning", "Using KEY_PAUSE").unwrap();
    assert_eq!(
        received.recv_timeout(TEST_TIMEOUT).unwrap(),
        ("Configuration warning".into(), "Using KEY_PAUSE".into())
    );
    let client = bus.connect();
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    menu.call::<_, _, ()>("Event", &(1_i32, "clicked", Value::from(0_i32), 0_u32))
        .unwrap();
    let (summary, body) = received.recv_timeout(TEST_TIMEOUT).unwrap();
    assert_eq!(summary, "Reload failed");
    assert!(body.contains("Permission denied"));
}

#[test]
fn startup_warning_notifies_once_even_if_tray_reconnects() {
    let bus = TestBus::start();
    let server = bus.connect();
    let (notifications, received) = mpsc::channel();
    server
        .object_server()
        .at(NOTIFICATIONS_PATH, Notifications(notifications))
        .unwrap();
    server.request_name(NOTIFICATIONS).unwrap();
    let mut warning = Some("Missing pair");
    for _ in 0..2 {
        let tray = bus.connect();
        let (sender, _) = InputEvents::new();
        bus.export(&tray, menu::Menu::new(sender));
        send_startup_warning(&tray, &mut warning);
    }
    assert_eq!(
        received.recv_timeout(TEST_TIMEOUT).unwrap(),
        (
            "Dictionary auto-switch disabled".into(),
            "Missing pair".into()
        )
    );
    assert!(received.try_recv().is_err());
}

#[test]
fn dictionary_menu_refreshes_sources_and_dispatches_the_selected_open_actions() {
    use std::os::fd::{AsFd, AsRawFd};
    use zbus::zvariant::{Fd, OwnedObjectPath};

    struct Portal(mpsc::Sender<String>);

    #[zbus::interface(name = "org.freedesktop.portal.OpenURI")]
    impl Portal {
        #[zbus(name = "OpenURI")]
        fn open_uri(
            &self,
            parent: &str,
            uri: &str,
            options: HashMap<String, OwnedValue>,
        ) -> OwnedObjectPath {
            assert!(parent.is_empty());
            assert!(options.is_empty());
            self.0.send(uri.into()).unwrap();
            "/opened".try_into().unwrap()
        }

        fn open_file(
            &self,
            parent: &str,
            fd: Fd<'_>,
            options: HashMap<String, OwnedValue>,
        ) -> OwnedObjectPath {
            assert!(parent.is_empty());
            assert!(bool::try_from(&options["writable"]).unwrap());
            let path = fs::read_link(format!("/proc/self/fd/{}", fd.as_fd().as_raw_fd())).unwrap();
            self.0.send(path.to_str().unwrap().into()).unwrap();
            "/opened".try_into().unwrap()
        }
    }

    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let desktop = bus.connect();
    let (opened, received) = mpsc::channel();
    desktop
        .object_server()
        .at("/org/freedesktop/portal/desktop", Portal(opened))
        .unwrap();
    desktop
        .request_name("org.freedesktop.portal.Desktop")
        .unwrap();

    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.toml");
    let sources = directory.path().join("dict-sources.toml");
    fs::write(&config, RUNTIME_CONFIG).unwrap();
    let (sender, _events) = InputEvents::new();
    export_runtime_menu(&tray, sender, &config, false, || Ok(2));
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();

    let load = |id| -> (u32, menu::Layout) {
        menu.call("GetLayout", &(id, -1_i32, Vec::<String>::new()))
            .unwrap()
    };
    let label =
        |item: &menu::Layout| -> String { String::try_from(item.1["label"].clone()).unwrap() };
    let children = |item: menu::Layout| -> Vec<menu::Layout> {
        item.2
            .into_iter()
            .map(|child| menu::Layout::try_from(child).unwrap())
            .collect()
    };
    let auto = load(3).1;
    assert_eq!(label(&auto), "Auto-switch");
    let download_id = children(auto)[0].0;
    let (revision, download) = load(download_id);
    let missing = children(download);
    assert_eq!(missing.len(), 1);
    assert!(label(&missing[0]).ends_with("dict-sources.toml is missing"));

    let show = || {
        menu.call::<_, _, bool>("AboutToShow", &(download_id,))
            .unwrap()
    };
    fs::write(&sources, crate::config::DEFAULT_DICT_SOURCES).unwrap();
    assert!(show());
    assert!(!show());
    let (updated, download) = load(download_id);
    assert!(updated > revision);
    let items = children(download);
    assert!(label(&items[0]).contains("2016"));
    assert!(label(&items[1]).contains("2018"));
    assert_eq!(
        String::try_from(items[2].1["type"].clone()).unwrap(),
        "separator"
    );
    assert_eq!(label(&items[3]), "Open dict-sources.toml");
    let actions = children(load(items[1].0).1);
    assert_eq!(label(&actions[0]), "Open in browser");
    assert_eq!(label(&actions[1]), "Download");
    click(&menu, actions[0].0);
    assert!(
        received
            .recv_timeout(TEST_TIMEOUT)
            .unwrap()
            .contains("/2018")
    );
    click(&menu, items[3].0);
    assert_eq!(
        received.recv_timeout(TEST_TIMEOUT).unwrap(),
        sources.to_str().unwrap()
    );

    fs::write(&sources, "invalid TOML").unwrap();
    fs::File::open(&sources)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    assert!(show());
    let broken = children(load(download_id).1);
    assert!(label(&broken[0]).starts_with(&format!("error: {}:", sources.display())));
    assert_eq!(label(&broken[2]), "Open dict-sources.toml");
    assert!(
        menu.call::<_, _, OwnedValue>("GetProperty", &(actions[0].0, "label"))
            .is_err()
    );

    fs::write(&sources, crate::config::DEFAULT_DICT_SOURCES).unwrap();
    fs::File::open(&sources)
        .unwrap()
        .set_modified(std::time::SystemTime::now())
        .unwrap();
    assert!(show());
    assert!(label(&children(load(download_id).1)[0]).contains("2016"));
    fs::remove_file(&sources).unwrap();
    assert!(show());
    assert_eq!(children(load(download_id).1).len(), 1);
}

#[test]
fn selected_dictionary_download_reuses_one_notification_and_saves_before_reload() {
    struct ProgressNotifications(mpsc::Sender<(u32, String, String)>);

    #[zbus::interface(name = "org.freedesktop.Notifications")]
    impl ProgressNotifications {
        #[allow(clippy::too_many_arguments)]
        fn notify(
            &self,
            _app_name: &str,
            replaces_id: u32,
            _app_icon: &str,
            summary: &str,
            body: &str,
            _actions: Vec<String>,
            _hints: HashMap<String, OwnedValue>,
            _expire_timeout: i32,
        ) -> u32 {
            self.0
                .send((replaces_id, summary.into(), body.into()))
                .unwrap();
            42
        }
    }

    let bus = TestBus::start();
    let tray = bus.connect();
    let client = bus.connect();
    let desktop = bus.connect();
    let (updates, received) = mpsc::channel();
    desktop
        .object_server()
        .at(NOTIFICATIONS_PATH, ProgressNotifications(updates))
        .unwrap();
    desktop.request_name(NOTIFICATIONS).unwrap();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.toml");
    fs::write(&path, RUNTIME_CONFIG).unwrap();
    fs::write(
        directory.path().join("dict-sources.toml"),
        crate::config::DEFAULT_DICT_SOURCES,
    )
    .unwrap();
    for (target, key) in [("us", "en"), ("ru", "ru")] {
        let dictionary_dir = directory
            .path()
            .join("dicts/frequency-words-2018")
            .join(target);
        fs::create_dir_all(&dictionary_dir).unwrap();
        fs::write(dictionary_dir.join(format!("{key}_full.txt")), "word 1\n").unwrap();
    }
    let (sender, events) = InputEvents::new();
    let (configuration, file) = crate::config::load_from(&path).unwrap();
    let mut exported_menu = menu::Menu::new(sender.clone());
    exported_menu.runtime = Some(Arc::new(menu::RuntimeMenu::new(
        sender,
        TrayEvents::new().0,
        &configuration,
        file,
        false,
        || Ok(3),
        || {
            Ok(vec![
                crate::layout::Layout::new("us", "", "", ""),
                crate::layout::Layout::new("us", "dvorak", "", ""),
                crate::layout::Layout::new("ru", "", "", ""),
            ])
        },
    )));
    bus.export(&tray, exported_menu);
    let menu = Proxy::new(
        &client,
        tray.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    let children = |id| -> Vec<menu::Layout> {
        let (_, layout): (u32, menu::Layout) = menu
            .call("GetLayout", &(id, 1_i32, Vec::<String>::new()))
            .unwrap();
        layout
            .2
            .into_iter()
            .map(|child| menu::Layout::try_from(child).unwrap())
            .collect()
    };
    let download = children(3)[0].0;
    let source = children(download)[1].0;
    click(&menu, children(source)[1].0);
    assert_eq!(
        wait_for_shutdown(&events, Instant::now() + TEST_TIMEOUT).unwrap(),
        Some(ShutdownReason::Restart)
    );

    let updates = received.try_iter().collect::<Vec<_>>();
    assert_eq!(updates[0].0, 0);
    assert_eq!(updates.last().unwrap().1, "Dictionaries saved");
    assert!(updates[1..].iter().all(|(id, _, _)| *id == 42));
    assert!(
        updates
            .iter()
            .any(|(_, _, body)| body == "Checking dictionary for us")
    );
    let config = fs::read_to_string(&path).unwrap();
    assert!(config.contains("dicts/frequency-words-2018/us/en_full.txt"));
    assert!(config.contains("dicts/frequency-words-2018/ru/ru_full.txt"));
    let (config, file) = crate::config::load_from(&path).unwrap();
    assert!(!config.general.auto_switch);
    let dictionaries = crate::dictionary::DictionaryAutoSwitch::load_with_progress(
        &config,
        file.directory(),
        &["us", "us", "ru"],
        |name| Ok(Arc::new(crate::layout::Layout::new(name, "", "", ""))),
        None,
    )
    .unwrap();
    assert!(dictionaries.is_pair_loaded());
    let reloaded = bus.connect();
    let (sender, _events) = InputEvents::new();
    export_runtime_menu(
        &reloaded,
        sender,
        &path,
        dictionaries.is_pair_loaded(),
        || Ok(3),
    );
    let reloaded_menu = Proxy::new(
        &client,
        reloaded.unique_name().unwrap().as_str(),
        MENU_PATH,
        MENU_INTERFACE,
    )
    .unwrap();
    assert_eq!(menu_property::<i32>(&reloaded_menu, 3, "toggle-state"), 0);
    assert!(!menu_property::<bool>(&reloaded_menu, 3, "enabled"));
}

mod theme;
