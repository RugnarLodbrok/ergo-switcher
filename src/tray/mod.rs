mod download;
mod download_menu;
mod hotkey_editor;
mod icons;
mod menu;
mod portal;

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::config::{Configuration, ConfigurationFile};
use crate::hotkeys::{HotkeyField, RecordingRequest, RecordingUpdate};
use crate::input_events::{InputEventMessage, InputEventSender, InputEvents};
use crate::lifecycle::ShutdownReason;
use icons::{Icon, IconCache};
use zbus::blocking::{Connection, Proxy, fdo::DBusProxy};
use zbus::zvariant::{ObjectPath, OwnedValue};

const APP_ID: &str = "ergo-switcher";
const APP_TITLE: &str = "Ergo Switcher";
const ITEM_INTERFACE: &str = "org.kde.StatusNotifierItem";
const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const NOTIFICATIONS: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const RETRY_DELAY: Duration = Duration::from_secs(1);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);
const DEFAULT_NOTIFICATION_TIMEOUT: i32 = -1;

type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

pub struct Tray;

pub(crate) enum TrayEvent {
    ManualPauseChanged,
    RecordHotkey(HotkeyField, Instant),
    HotkeyUpdate(RecordingRequest, RecordingUpdate),
    KeyboardMonitoringFailed,
    RecordingNotificationClosed(RecordingRequest, u32),
    PortalSignal(Arc<()>, zbus::Message),
}

#[derive(Clone)]
pub(crate) struct TrayEvents(mpsc::Sender<TrayEvent>);

impl TrayEvents {
    pub(crate) fn new() -> (Self, mpsc::Receiver<TrayEvent>) {
        let (sender, receiver) = mpsc::channel();
        (Self(sender), receiver)
    }

    pub(crate) fn manual_pause_changed(&self) {
        let _ = self.0.send(TrayEvent::ManualPauseChanged);
    }

    fn record_hotkey(&self, field: HotkeyField) -> zbus::fdo::Result<()> {
        self.0
            .send(TrayEvent::RecordHotkey(field, Instant::now()))
            .map_err(|_| zbus::fdo::Error::Failed("Tray event channel closed".into()))
    }

    pub(crate) fn hotkey_update(&self, request: RecordingRequest, update: RecordingUpdate) {
        let _ = self.0.send(TrayEvent::HotkeyUpdate(request, update));
    }

    pub(crate) fn keyboard_monitoring_failed(&self) {
        let _ = self.0.send(TrayEvent::KeyboardMonitoringFailed);
    }
}

impl Tray {
    pub fn start(
        sender: InputEventSender,
        config: &Configuration,
        config_file: ConfigurationFile,
        is_dictionary_pair_loaded: bool,
        warning: Option<&'static str>,
    ) -> io::Result<TrayEvents> {
        let (events, receiver) = TrayEvents::new();
        let runtime = menu::RuntimeMenu::new(
            sender.clone(),
            events.clone(),
            config,
            config_file,
            is_dictionary_pair_loaded,
            crate::kde::layout_count,
            crate::kde::active_layouts,
        );
        let mut menu = menu::Menu::new(sender);
        menu.runtime = Some(Arc::new(runtime));
        thread::Builder::new()
            .name("system-tray".into())
            .spawn(move || maintain(menu, warning, receiver))?;
        Ok(events)
    }

    pub fn run_error(
        error: String,
        sender: InputEventSender,
        events: InputEvents,
    ) -> io::Result<ShutdownReason> {
        let connection = Connection::session().map_err(io::Error::other)?;
        export_error(
            &connection,
            menu::Menu::new(sender),
            &error,
            IconCache::prepare(),
        )
        .map_err(io::Error::other)?;
        let mut owner = None;
        register(&connection, &mut owner)
            .map_err(|error| io::Error::other(format!("tray registration: {error}")))?;
        notify_configuration_error(&connection, &error)?;
        loop {
            if let Some(reason) = wait_for_shutdown(&events, Instant::now() + RETRY_DELAY)? {
                return Ok(reason);
            }
            register(&connection, &mut owner)
                .map_err(|error| io::Error::other(format!("tray registration: {error}")))?;
            DBusProxy::new(&connection)
                .and_then(|proxy| {
                    proxy
                        .get_name_owner(NOTIFICATIONS.try_into()?)
                        .map(|_| ())
                        .map_err(Into::into)
                })
                .map_err(|error| io::Error::other(format!("notification service: {error}")))?;
        }
    }
}

fn export_error(
    connection: &Connection,
    menu: menu::Menu,
    error: &str,
    cache: IconCache,
) -> zbus::Result<()> {
    export(
        connection,
        menu,
        Item {
            error: Some(error.into()),
            cache,
            icon: Icon::Error,
        },
    )
}

fn notify_configuration_error(connection: &Connection, error: &str) -> io::Result<()> {
    notify(connection, "Configuration error", error)
        .map_err(|error| io::Error::other(format!("notification: {error}")))
}

fn export(connection: &Connection, mut menu: menu::Menu, item: Item) -> zbus::Result<()> {
    menu.icon_theme_path = item.cache.theme_path().into();
    connection.object_server().at(ITEM_PATH, item)?;
    connection.object_server().at(MENU_PATH, menu)?;
    Ok(())
}

fn wait_for_shutdown(
    events: &InputEvents,
    deadline: Instant,
) -> io::Result<Option<ShutdownReason>> {
    while let Some(event) = events.wait(Some(deadline))? {
        match event {
            InputEventMessage::Shutdown(reason) => return Ok(Some(reason)),
            InputEventMessage::DeviceError(error) => return Err(error),
            _ => {}
        }
    }
    Ok(None)
}

fn maintain(menu: menu::Menu, mut warning: Option<&str>, events: mpsc::Receiver<TrayEvent>) {
    let mut delay = RETRY_DELAY;
    loop {
        match maintain_connection(&mut delay, &menu, &mut warning, &events) {
            Ok(()) => return,
            Err(error) => {
                log::warn!("ergo-switcher: tray registration: {error}");
                thread::sleep(delay);
                delay = (delay * 2).min(MAX_RETRY_DELAY);
            }
        }
    }
}

fn maintain_connection(
    delay: &mut Duration,
    menu: &menu::Menu,
    warning: &mut Option<&str>,
    events: &mpsc::Receiver<TrayEvent>,
) -> zbus::Result<()> {
    let connection = Connection::session()?;
    run_connection(
        &connection,
        delay,
        menu,
        warning,
        events,
        IconCache::prepare(),
    )
}

fn run_connection(
    connection: &Connection,
    delay: &mut Duration,
    menu: &menu::Menu,
    warning: &mut Option<&str>,
    events: &mpsc::Receiver<TrayEvent>,
    cache: IconCache,
) -> zbus::Result<()> {
    let portal = menu.tray_events().and_then(|events| {
        portal::Subscription::start(connection, events)
            .inspect_err(|error| {
                log::warn!("ergo-switcher: cannot subscribe to the Settings portal: {error}")
            })
            .ok()
    });
    let icon = portal::read(connection, portal::SERVICE).unwrap_or(Icon::Light);
    export_runtime(connection, menu, cache, icon)?;
    send_startup_warning(connection, warning);
    maintain_registration(connection, delay, menu, events, portal.as_ref())
}

fn export_runtime(
    connection: &Connection,
    menu: &menu::Menu,
    cache: IconCache,
    icon: Icon,
) -> zbus::Result<()> {
    menu.refresh();
    menu.refresh_downloads();
    menu.refresh_manual_pause()?;
    export(
        connection,
        menu.clone(),
        Item {
            error: None,
            cache,
            icon,
        },
    )
}

fn maintain_registration(
    connection: &Connection,
    delay: &mut Duration,
    menu: &menu::Menu,
    events: &mpsc::Receiver<TrayEvent>,
    portal: Option<&portal::Subscription>,
) -> zbus::Result<()> {
    let mut owner = None;
    let mut next_registration = Instant::now();
    let mut editor = hotkey_editor::HotkeyEditor::new(connection, menu);
    loop {
        if Instant::now() >= next_registration {
            let result = register(connection, &mut owner);
            next_registration = Instant::now() + *delay;
            match result {
                Ok(()) => *delay = RETRY_DELAY,
                Err(error) if connection.is_closed() => {
                    editor.cancel();
                    return Err(error);
                }
                Err(error) => {
                    log::warn!("ergo-switcher: tray registration: {error}");
                    *delay = (*delay * 2).min(MAX_RETRY_DELAY);
                }
            }
        }
        match events.recv_timeout(next_registration.saturating_duration_since(Instant::now())) {
            Ok(TrayEvent::ManualPauseChanged) => {
                if let Err(error) = menu::Menu::publish_manual_pause(connection) {
                    log::warn!("ergo-switcher: cannot update manual pause in the tray: {error}");
                }
            }
            Ok(TrayEvent::RecordHotkey(field, at)) => {
                if let Err(error) = editor.start(RecordingRequest::new(field, at)) {
                    log::warn!("ergo-switcher: cannot start recording a hotkey: {error}");
                }
            }
            Ok(TrayEvent::HotkeyUpdate(request, update)) => {
                if let Err(error) = editor.update(request, update) {
                    log::warn!("ergo-switcher: cannot update hotkey notification: {error}");
                }
            }
            Ok(TrayEvent::KeyboardMonitoringFailed) => {
                if let Err(error) = notify_keyboard_monitoring_failure(connection) {
                    log::warn!("ergo-switcher: cannot show keyboard monitoring failure: {error}");
                }
            }
            Ok(TrayEvent::RecordingNotificationClosed(request, id)) => {
                editor.dismissed(request, id)
            }
            Ok(TrayEvent::PortalSignal(subscription, signal)) => {
                if portal.is_some_and(|portal| portal.matches(&subscription))
                    && let Some(icon) = portal::icon_for_signal(connection, &signal)
                    && let Err(error) = publish_icon(connection, icon)
                {
                    log::warn!("ergo-switcher: cannot update the tray icon: {error}");
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

fn publish_icon(connection: &Connection, icon: Icon) -> zbus::Result<()> {
    let interface = connection.object_server().interface::<_, Item>(ITEM_PATH)?;
    {
        let mut item = interface.get_mut();
        if item.icon == icon {
            return Ok(());
        }
        item.icon = icon;
    }
    for signal in ["NewIcon", "NewToolTip"] {
        connection.emit_signal(None::<&str>, ITEM_PATH, ITEM_INTERFACE, signal, &())?;
    }
    Ok(())
}

fn send_startup_warning(connection: &Connection, warning: &mut Option<&str>) {
    if let Some(warning) = warning.take()
        && let Err(error) = notify(connection, "Dictionary auto-switch disabled", warning)
    {
        log::warn!("ergo-switcher: cannot send startup notification: {error}");
    }
}

fn register(connection: &Connection, registered_owner: &mut Option<String>) -> zbus::Result<()> {
    let owner = match DBusProxy::new(connection)?.get_name_owner(WATCHER.try_into()?) {
        Ok(owner) => owner.to_string(),
        Err(error) => {
            *registered_owner = None;
            return Err(error.into());
        }
    };
    if registered_owner.as_ref() == Some(&owner) {
        return Ok(());
    }
    let proxy = Proxy::new(connection, owner.as_str(), WATCHER_PATH, WATCHER)?;
    proxy.call::<_, _, ()>("RegisterStatusNotifierItem", &(ITEM_PATH,))?;
    drop(proxy);
    *registered_owner = Some(owner);
    Ok(())
}

fn notify(connection: &Connection, summary: &str, body: &str) -> zbus::Result<()> {
    notify_replacing(connection, 0, summary, body).map(|_| ())
}

fn notify_keyboard_monitoring_failure(connection: &Connection) -> zbus::Result<()> {
    notify(
        connection,
        "Ergo Switcher",
        "Could not resume keyboard monitoring",
    )
}

fn notify_replacing(
    connection: &Connection,
    replaces_id: u32,
    summary: &str,
    body: &str,
) -> zbus::Result<u32> {
    let proxy = Proxy::new(connection, NOTIFICATIONS, NOTIFICATIONS_PATH, NOTIFICATIONS)?;
    send_notification(
        &proxy,
        replaces_id,
        summary,
        body,
        DEFAULT_NOTIFICATION_TIMEOUT,
    )
}

fn send_notification(
    proxy: &Proxy<'_>,
    replaces_id: u32,
    summary: &str,
    body: &str,
    timeout: i32,
) -> zbus::Result<u32> {
    let icon = proxy
        .connection()
        .object_server()
        .interface::<_, Item>(ITEM_PATH)
        .map(|interface| {
            let item = interface.get();
            item.cache.notification_path(item.icon)
        })
        .unwrap_or_default();
    let hints: HashMap<&str, OwnedValue> = HashMap::new();
    proxy.call(
        "Notify",
        &(
            APP_TITLE,
            replaces_id,
            icon,
            summary,
            body,
            Vec::<String>::new(),
            hints,
            timeout,
        ),
    )
}

struct Item {
    error: Option<String>,
    cache: IconCache,
    icon: Icon,
}

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        APP_ID
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        APP_TITLE
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        self.cache.theme_path()
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        self.icon.name()
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps {
        Vec::new()
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_pixmap(&self) -> Pixmaps {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_pixmap(&self) -> Pixmaps {
        Vec::new()
    }

    #[zbus(property)]
    fn attention_movie_name(&self) -> &str {
        ""
    }

    #[zbus(property, name = "ToolTip")]
    fn tool_tip(&self) -> (&str, Pixmaps, &str, &str) {
        (
            self.icon_name(),
            Vec::new(),
            APP_TITLE,
            self.error
                .as_deref()
                .unwrap_or("Reload to apply configuration changes"),
        )
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'_> {
        ObjectPath::try_from(MENU_PATH).unwrap()
    }

    fn activate(&self, x: i32, y: i32) {
        let _ = (x, y);
    }
    fn secondary_activate(&self, x: i32, y: i32) {
        let _ = (x, y);
    }
    fn context_menu(&self, x: i32, y: i32) {
        let _ = (x, y);
    }
    fn scroll(&self, delta: i32, orientation: &str) {
        let _ = (delta, orientation);
    }
}

#[cfg(test)]
mod tests;
