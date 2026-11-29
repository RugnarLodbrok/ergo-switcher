use super::*;
use std::thread::JoinHandle;
use zbus::blocking::{MessageIterator, proxy::Builder};
use zbus::proxy::CacheProperties;
use zbus::{MatchRule, Task, message};

struct Settings {
    reply: Option<u32>,
    reads: mpsc::Sender<()>,
}

#[zbus::interface(name = "org.freedesktop.portal.Settings")]
impl Settings {
    fn read_all(
        &self,
        namespaces: Vec<String>,
    ) -> zbus::fdo::Result<HashMap<String, HashMap<String, OwnedValue>>> {
        assert_eq!(namespaces, [portal::APPEARANCE]);
        self.reads.send(()).unwrap();
        let value = self
            .reply
            .ok_or_else(|| zbus::fdo::Error::Failed("ReadAll failed".into()))?;
        Ok(HashMap::from([(
            portal::APPEARANCE.into(),
            HashMap::from([(portal::COLOR_SCHEME.into(), value.into())]),
        )]))
    }
}

struct TestPortal {
    connection: Connection,
    reads: mpsc::Receiver<()>,
}

impl TestPortal {
    fn start(bus: &TestBus, reply: Option<u32>) -> Self {
        let connection = bus.connect();
        let (sent, reads) = mpsc::channel();
        connection
            .object_server()
            .at(portal::PATH, Settings { reply, reads: sent })
            .unwrap();
        connection.request_name(portal::SERVICE).unwrap();
        Self { connection, reads }
    }

    fn change(&self, scheme: u32) {
        self.connection
            .emit_signal(
                None::<&str>,
                portal::PATH,
                portal::SETTINGS,
                "SettingChanged",
                &(
                    portal::APPEARANCE,
                    portal::COLOR_SCHEME,
                    Value::from(scheme),
                ),
            )
            .unwrap();
    }

    fn wait_for_read(&self) {
        self.reads.recv_timeout(TEST_TIMEOUT).unwrap();
    }
}

struct RunningTray {
    tray: Connection,
    item: Proxy<'static>,
    signals: mpsc::Receiver<String>,
    registrations: Arc<Mutex<Vec<String>>>,
    events: TrayEvents,
    worker: Option<JoinHandle<zbus::Result<()>>>,
    _watcher: Connection,
    input_events: InputEvents,
    _listener: Task<()>,
}

impl RunningTray {
    fn start(bus: &TestBus) -> Self {
        let tray = bus.connect();
        let (watcher, registrations) = bus.watcher();
        let client = bus.connect();
        let item = Builder::<Proxy<'static>>::new(&client)
            .destination(tray.unique_name().unwrap().to_owned())
            .unwrap()
            .path(ITEM_PATH)
            .unwrap()
            .interface(ITEM_INTERFACE)
            .unwrap()
            .cache_properties(CacheProperties::No)
            .build()
            .unwrap();
        let (notifications, signals) = mpsc::channel();
        let listener = listen_for_item_signals(&client, &tray, notifications);

        let dir = &bus.cache;
        let path = dir.path().join("config.toml");
        fs::write(&path, RUNTIME_CONFIG).unwrap();
        let (config, file) = crate::config::load_from(&path).unwrap();
        let (input, input_events) = InputEvents::new();
        let (events, receiver) = TrayEvents::new();
        let runtime = menu::RuntimeMenu::new(
            input.clone(),
            events.clone(),
            &config,
            file,
            false,
            || Ok(2),
            || Ok(Vec::new()),
        );
        let mut menu = menu::Menu::new(input);
        menu.runtime = Some(Arc::new(runtime));
        let connection = tray.clone();
        let cache = bus.icon_cache();
        let worker = thread::spawn(move || {
            let mut delay = RETRY_DELAY;
            run_connection(&connection, &mut delay, &menu, &mut None, &receiver, cache)
        });
        let deadline = Instant::now() + TEST_TIMEOUT;
        let Some(InputEventMessage::GetManualPause(reply)) =
            input_events.wait(Some(deadline)).unwrap()
        else {
            panic!("tray did not request manual pause state");
        };
        reply.send(false).unwrap();
        let tray = Self {
            tray,
            item,
            signals,
            registrations,
            events,
            worker: Some(worker),
            _watcher: watcher,
            input_events,
            _listener: listener,
        };
        let deadline = Instant::now() + TEST_TIMEOUT;
        while tray.registrations.lock().unwrap().is_empty() {
            assert!(Instant::now() < deadline, "tray did not register");
            thread::sleep(Duration::from_millis(5));
        }
        tray
    }

    fn assert_icon(&self, icon: Icon) {
        assert_eq!(
            self.item.get_property::<String>("IconName").unwrap(),
            icon.name()
        );
        let tip: (String, Pixmaps, String, String) = self.item.get_property("ToolTip").unwrap();
        assert_eq!(tip.0, icon.name());
    }

    fn assert_icon_changed(&self, icon: Icon) {
        for expected in ["NewIcon", "NewToolTip"] {
            assert_eq!(self.signals.recv_timeout(TEST_TIMEOUT).unwrap(), expected);
        }
        self.assert_icon(icon);
        assert_eq!(*self.registrations.lock().unwrap(), [ITEM_PATH]);
    }
}

impl Drop for RunningTray {
    fn drop(&mut self) {
        let _ = self.tray.clone().close();
        let _ = self.worker.take().unwrap().join();
    }
}

fn listen_for_item_signals(
    client: &Connection,
    tray: &Connection,
    notifications: mpsc::Sender<String>,
) -> Task<()> {
    use std::future::poll_fn;
    use std::pin::Pin;
    use zbus::export::futures_core::Stream;

    let rule = MatchRule::builder()
        .msg_type(message::Type::Signal)
        .sender(tray.unique_name().unwrap().to_owned())
        .unwrap()
        .path(ITEM_PATH)
        .unwrap()
        .interface(ITEM_INTERFACE)
        .unwrap()
        .build();
    let mut signals = MessageIterator::for_match_rule(rule, client, None)
        .unwrap()
        .into_inner();
    client.inner().executor().spawn(
        async move {
            while let Some(Ok(signal)) =
                poll_fn(|context| Pin::new(&mut signals).poll_next(context)).await
            {
                let header = signal.header();
                let member = header.member().unwrap();
                if notifications.send(member.as_str().into()).is_err() {
                    break;
                }
            }
        },
        "observe tray icon updates",
    )
}

fn recording_service(bus: &TestBus) -> (Connection, mpsc::Receiver<RecordingNotice>) {
    let notifications = bus.connect();
    let (sent, received) = mpsc::channel();
    notifications
        .object_server()
        .at(
            NOTIFICATIONS_PATH,
            RecordingNotifications {
                next_id: AtomicUsize::new(1),
                notices: sent,
                closed: mpsc::channel().0,
            },
        )
        .unwrap();
    notifications.request_name(NOTIFICATIONS).unwrap();
    (notifications, received)
}

#[test]
fn uses_portal_scheme_on_registration_or_light_when_unavailable() {
    for (scheme, icon) in [
        (None, Icon::Light),
        (Some(0), Icon::Light),
        (Some(1), Icon::Dark),
        (Some(2), Icon::Light),
        (Some(99), Icon::Light),
    ] {
        let bus = TestBus::start();
        let portal = scheme.map(|value| TestPortal::start(&bus, Some(value)));
        let tray = RunningTray::start(&bus);
        tray.assert_icon(icon);
        if let Some(portal) = portal {
            portal.wait_for_read();
        }
    }
}

#[test]
fn theme_change_updates_the_tray_and_the_next_notification() {
    let bus = TestBus::start();
    let portal = TestPortal::start(&bus, Some(2));
    let (_notifications, notices) = recording_service(&bus);
    let tray = RunningTray::start(&bus);
    let theme_path = tray.item.get_property::<String>("IconThemePath").unwrap();
    assert!(Path::new(&theme_path).is_absolute());

    tray.events
        .0
        .send(TrayEvent::RecordHotkey(HotkeyField::Switch, Instant::now()))
        .unwrap();
    let Some(InputEventMessage::StartHotkeyRecording(request)) = tray
        .input_events
        .wait(Some(Instant::now() + TEST_TIMEOUT))
        .unwrap()
    else {
        panic!("tray did not start hotkey recording");
    };
    let first = notices.recv_timeout(TEST_TIMEOUT).unwrap();
    assert_eq!(
        first.icon,
        Icon::Light.file(Path::new(&theme_path)).to_str().unwrap()
    );

    portal.change(1);
    tray.assert_icon_changed(Icon::Dark);
    assert_eq!(
        tray.item.get_property::<String>("IconThemePath").unwrap(),
        theme_path
    );
    assert!(notices.try_recv().is_err());

    tray.events
        .hotkey_update(request, RecordingUpdate::CancelledByUser);
    let next = notices.recv_timeout(TEST_TIMEOUT).unwrap();
    assert_eq!(next.replaces, first.id);
    assert_eq!(
        next.icon,
        Icon::Dark.file(Path::new(&theme_path)).to_str().unwrap()
    );

    notify(&tray.tray, "Ordinary notification", "New notification").unwrap();
    let ordinary = notices.recv_timeout(TEST_TIMEOUT).unwrap();
    assert_eq!(ordinary.replaces, 0);
    assert_eq!(ordinary.icon, next.icon);
}

#[test]
fn recovers_when_the_portal_appears_and_preserves_the_last_icon_on_failure() {
    let bus = TestBus::start();
    let tray = RunningTray::start(&bus);
    tray.assert_icon(Icon::Light);

    let portal = TestPortal::start(&bus, Some(1));
    portal.wait_for_read();
    tray.assert_icon_changed(Icon::Dark);
    portal.connection.release_name(portal::SERVICE).unwrap();
    drop(portal);

    let failed_portal = TestPortal::start(&bus, None);
    failed_portal.wait_for_read();
    assert!(
        tray.signals
            .recv_timeout(Duration::from_millis(100))
            .is_err()
    );
    tray.assert_icon(Icon::Dark);
    failed_portal
        .connection
        .release_name(portal::SERVICE)
        .unwrap();
    drop(failed_portal);

    let replacement = TestPortal::start(&bus, Some(2));
    replacement.wait_for_read();
    tray.assert_icon_changed(Icon::Light);
    replacement.change(1);
    tray.assert_icon_changed(Icon::Dark);
    assert!(
        replacement
            .reads
            .recv_timeout(Duration::from_millis(100))
            .is_err()
    );
}

#[test]
fn configuration_error_uses_the_red_icon_even_when_the_portal_changes_theme() {
    let bus = TestBus::start();
    let portal = TestPortal::start(&bus, Some(1));
    let (_notifications, notices) = recording_service(&bus);
    let tray = bus.connect();
    let cache = bus.icon_cache();
    let red = cache.notification_path(Icon::Error);
    let (input, _) = InputEvents::new();
    export_error(&tray, menu::Menu::new(input), "Invalid config", cache).unwrap();
    let (_watcher, _) = bus.watcher();
    register(&tray, &mut None).unwrap();
    notify_configuration_error(&tray, "Invalid config").unwrap();
    assert_eq!(notices.recv_timeout(TEST_TIMEOUT).unwrap().icon, red);
    portal.change(2);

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
    assert!(portal.reads.try_recv().is_err());
    notify_configuration_error(&tray, "Still invalid").unwrap();
    assert_eq!(notices.recv_timeout(TEST_TIMEOUT).unwrap().icon, red);
}
