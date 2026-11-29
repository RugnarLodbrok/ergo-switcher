use std::collections::HashMap;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use zbus::blocking::{Connection, MessageIterator, fdo::DBusProxy};
use zbus::export::ordered_stream::{OrderedStreamExt, join};
use zbus::zvariant::OwnedValue;
use zbus::{MatchRule, Message, Task, message};

use super::{Icon, TrayEvent, TrayEvents};

pub(super) const SERVICE: &str = "org.freedesktop.portal.Desktop";
pub(super) const PATH: &str = "/org/freedesktop/portal/desktop";
pub(super) const SETTINGS: &str = "org.freedesktop.portal.Settings";
pub(super) const APPEARANCE: &str = "org.freedesktop.appearance";
pub(super) const COLOR_SCHEME: &str = "color-scheme";
const SETTING_CHANGED: &str = "SettingChanged";
const NAME_OWNER_CHANGED: &str = "NameOwnerChanged";
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const READ_TIMEOUT: Duration = Duration::from_secs(2);

type Settings = HashMap<String, HashMap<String, OwnedValue>>;

pub(super) struct Subscription {
    id: Arc<()>,
    _listener: Task<()>,
}

impl Subscription {
    pub(super) fn start(connection: &Connection, events: TrayEvents) -> zbus::Result<Self> {
        let owner = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .sender(BUS)?
            .path(BUS_PATH)?
            .interface(BUS)?
            .member(NAME_OWNER_CHANGED)?
            .arg(0, SERVICE)?
            .build();
        let settings = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .sender(SERVICE)?
            .path(PATH)?
            .interface(SETTINGS)?
            .member(SETTING_CHANGED)?
            .arg(0, APPEARANCE)?
            .arg(1, COLOR_SCHEME)?
            .build();
        let owners = MessageIterator::for_match_rule(owner, connection, None)?.into_inner();
        let settings = MessageIterator::for_match_rule(settings, connection, None)?.into_inner();
        // Keep owner changes and theme changes in the order received from the bus.
        let mut signals = join(owners, settings);
        let id = Arc::new(()); // Ignore events queued by a previous tray connection.
        let subscription = Arc::clone(&id);
        let listener = connection.inner().executor().spawn(
            async move {
                while let Some(Ok(signal)) = signals.next().await {
                    if events
                        .0
                        .send(TrayEvent::PortalSignal(subscription.clone(), signal))
                        .is_err()
                    {
                        break;
                    }
                }
            },
            "tray Settings portal signals",
        );
        Ok(Self {
            id,
            _listener: listener,
        })
    }

    pub(super) fn matches(&self, id: &Arc<()>) -> bool {
        Arc::ptr_eq(&self.id, id)
    }
}

pub(super) fn icon_for_signal(connection: &Connection, signal: &Message) -> Option<Icon> {
    let header = signal.header();
    let body = signal.body();
    match header.member()?.as_str() {
        NAME_OWNER_CHANGED => {
            let (SERVICE, _, owner) = body.deserialize::<(&str, &str, &str)>().ok()? else {
                return None;
            };
            if owner.is_empty() || !is_current_owner(connection, owner) {
                return None;
            }
            read(connection, owner)
        }
        SETTING_CHANGED => {
            let (APPEARANCE, COLOR_SCHEME, value) =
                body.deserialize::<(&str, &str, OwnedValue)>().ok()?
            else {
                return None;
            };
            let scheme = u32::try_from(value).ok()?;
            is_current_owner(connection, header.sender()?.as_str()).then(|| icon(Some(scheme)))
        }
        _ => None,
    }
}

fn is_current_owner(connection: &Connection, sender: &str) -> bool {
    DBusProxy::new(connection)
        .and_then(|proxy| Ok(proxy.get_name_owner(SERVICE.try_into()?)?))
        .is_ok_and(|owner| owner.as_str() == sender)
}

pub(super) fn read(connection: &Connection, destination: &str) -> Option<Icon> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let connection = connection.inner();
    let portal = connection.clone();
    let destination = destination.to_owned();
    let _request = connection.executor().spawn(
        async move {
            let result = portal
                .call_method(
                    Some(destination.as_str()),
                    PATH,
                    Some(SETTINGS),
                    "ReadAll",
                    &(vec![APPEARANCE],),
                )
                .await
                .and_then(|reply| reply.body().deserialize::<Settings>());
            let _ = sender.send(result);
        },
        "read tray color scheme",
    );
    let settings = receiver.recv_timeout(READ_TIMEOUT).ok()?.ok()?;
    let value = settings
        .get(APPEARANCE)
        .and_then(|appearance| appearance.get(COLOR_SCHEME))
        .and_then(|value| u32::try_from(value).ok());
    Some(icon(value))
}

fn icon(value: Option<u32>) -> Icon {
    if value == Some(1) {
        Icon::Dark
    } else {
        Icon::Light
    }
}
