use std::future::poll_fn;
use std::pin::Pin;

use zbus::blocking::{Connection, MessageIterator, Proxy, fdo::DBusProxy};
use zbus::export::futures_core::Stream;
use zbus::{MatchRule, Task, message};

use super::menu::{Menu, hotkey_label};
use super::{
    DEFAULT_NOTIFICATION_TIMEOUT, NOTIFICATIONS, NOTIFICATIONS_PATH, TrayEvent, TrayEvents,
};
use crate::hotkeys::{HotkeyField, RecordingRequest, RecordingUpdate};

const PERSISTENT_TIMEOUT: i32 = 0;
const RESULT_TIMEOUT_MS: i32 = 3000;
const DISMISSED_BY_USER: u32 = 2;
const NOTIFICATION_CLOSED: &str = "NotificationClosed";
const CLOSE_NOTIFICATION: &str = "CloseNotification";
const CANCEL_HINT: &str = "Esc to cancel";
const PRESS_MODIFIERS: &str = "Press modifiers…";
const MODIFIERS_ONLY: &str = "Only Ctrl, Alt, Shift, and Meta are allowed";
const PRESS_HOTKEY: &str = "Press a key or shortcut…";
const RELEASE_TO_SAVE: &str = "Release to save · Esc to cancel";
const RELEASE_OR_PRESS_KEY: &str = "Release to save or press another key · Esc to cancel";
const SAVED: &str = "✓ Saved";
const SAVE_FAILED: &str = "Applied for this session · Save failed";
const CANCELLED: &str = "Cancelled";
const INACTIVITY_CANCELLED: &str = "Cancelled due to inactivity";
const RELEASE_KEYS: &str = "Please release all keys";
const GRAB_FAILED: &str = "Could not grab keyboard";

pub(super) struct HotkeyEditor<'a> {
    connection: &'a Connection,
    menu: &'a Menu,
    notification: Option<RecordingNotification>,
}

impl<'a> HotkeyEditor<'a> {
    pub(super) fn new(connection: &'a Connection, menu: &'a Menu) -> Self {
        Self {
            connection,
            menu,
            notification: None,
        }
    }

    pub(super) fn start(&mut self, request: RecordingRequest) -> zbus::Result<()> {
        self.cancel();
        let Some(events) = self.menu.tray_events() else {
            return Ok(());
        };
        let notification = RecordingNotification::start(self.connection, request, events)?;
        if self.menu.start_hotkey_recording(request) {
            self.notification = Some(notification);
            Ok(())
        } else {
            notification.close()?;
            Err(zbus::Error::Failure("Input event channel closed".into()))
        }
    }

    pub(super) fn cancel(&mut self) {
        if let Some(notification) = self.notification.take() {
            self.menu.cancel_hotkey_recording(notification.request);
            if !self.connection.is_closed()
                && let Err(error) = notification.close()
            {
                log::warn!("true-switcher: cannot close hotkey notification: {error}");
            }
        }
    }

    pub(super) fn dismissed(&mut self, request: RecordingRequest, id: u32) {
        if let Some(notification) = &mut self.notification
            && notification.request == request
            && notification.id == Some(id)
        {
            notification.id = None;
            self.menu.cancel_hotkey_recording(request);
        }
    }

    pub(super) fn update(
        &mut self,
        request: RecordingRequest,
        update: RecordingUpdate,
    ) -> zbus::Result<()> {
        let is_saved = if let RecordingUpdate::Applied(hotkey) = update {
            self.menu
                .save_hotkey(self.connection, request.field, hotkey)
        } else {
            false
        };
        if !self
            .notification
            .as_ref()
            .is_some_and(|notification| notification.request == request)
        {
            return Ok(());
        }
        let preview = match &update {
            RecordingUpdate::ReleaseKeys => Some(RELEASE_KEYS.into()),
            RecordingUpdate::Started => Some(prompt(request.field)),
            RecordingUpdate::Preview(hotkey) => {
                let hint = if request.field == HotkeyField::Teach {
                    RELEASE_TO_SAVE
                } else {
                    RELEASE_OR_PRESS_KEY
                };
                Some(body(&hotkey.to_string(), hint))
            }
            RecordingUpdate::ModifiersOnly => Some(body(MODIFIERS_ONLY, CANCEL_HINT)),
            RecordingUpdate::AwaitingModifiers => Some(body(PRESS_MODIFIERS, CANCEL_HINT)),
            _ => None,
        };
        if let Some(preview) = preview {
            return self
                .notification
                .as_mut()
                .unwrap()
                .replace(&preview, PERSISTENT_TIMEOUT);
        }
        let mut notification = self.notification.take().unwrap();
        match update {
            RecordingUpdate::Applied(hotkey) => {
                let (status, timeout) = if is_saved {
                    (SAVED, RESULT_TIMEOUT_MS)
                } else {
                    (SAVE_FAILED, DEFAULT_NOTIFICATION_TIMEOUT)
                };
                notification.replace(&body(&hotkey.to_string(), status), timeout)
            }
            RecordingUpdate::Cancelled => notification.close(),
            RecordingUpdate::CancelledByUser => notification.replace(CANCELLED, RESULT_TIMEOUT_MS),
            RecordingUpdate::TimedOut => {
                notification.replace(INACTIVITY_CANCELLED, RESULT_TIMEOUT_MS)
            }
            RecordingUpdate::GrabFailed => notification.replace(GRAB_FAILED, RESULT_TIMEOUT_MS),
            RecordingUpdate::Conflict(error) => {
                notification.replace(&escape(&error), DEFAULT_NOTIFICATION_TIMEOUT)
            }
            RecordingUpdate::Preview(_)
            | RecordingUpdate::ReleaseKeys
            | RecordingUpdate::Started
            | RecordingUpdate::ModifiersOnly
            | RecordingUpdate::AwaitingModifiers => {
                unreachable!("preview handled before taking notification")
            }
        }
    }
}

struct RecordingNotification {
    request: RecordingRequest,
    proxy: Proxy<'static>,
    id: Option<u32>,
    _listener: Task<()>,
}

impl RecordingNotification {
    fn start(
        connection: &Connection,
        request: RecordingRequest,
        events: TrayEvents,
    ) -> zbus::Result<Self> {
        let owner = DBusProxy::new(connection)?.get_name_owner(NOTIFICATIONS.try_into()?)?;
        let rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .sender(owner.clone())?
            .path(NOTIFICATIONS_PATH)?
            .interface(NOTIFICATIONS)?
            .member(NOTIFICATION_CLOSED)?
            .build();
        let mut signals = MessageIterator::for_match_rule(rule, connection, None)?.into_inner();
        let listener = connection.inner().executor().spawn(
            async move {
                while let Some(Ok(signal)) =
                    poll_fn(|cx| Pin::new(&mut signals).poll_next(cx)).await
                {
                    if let Ok((id, DISMISSED_BY_USER)) = signal.body().deserialize::<(u32, u32)>() {
                        let _ = events
                            .0
                            .send(TrayEvent::RecordingNotificationClosed(request, id));
                    }
                }
            },
            NOTIFICATION_CLOSED,
        );
        let proxy = Proxy::new_owned(connection.clone(), owner, NOTIFICATIONS_PATH, NOTIFICATIONS)?;
        let id = super::send_notification(
            &proxy,
            0,
            hotkey_label(request.field),
            "",
            PERSISTENT_TIMEOUT,
        )?;
        Ok(Self {
            request,
            proxy,
            id: Some(id),
            _listener: listener,
        })
    }

    fn replace(&mut self, body: &str, timeout: i32) -> zbus::Result<()> {
        if let Some(id) = self.id {
            self.id = Some(super::send_notification(
                &self.proxy,
                id,
                hotkey_label(self.request.field),
                body,
                timeout,
            )?);
        }
        Ok(())
    }

    fn close(self) -> zbus::Result<()> {
        if let Some(id) = self.id {
            self.proxy.call::<_, _, ()>(CLOSE_NOTIFICATION, &(id,))?;
        }
        Ok(())
    }
}

fn prompt(field: HotkeyField) -> String {
    let prompt = if field == HotkeyField::Teach {
        PRESS_MODIFIERS
    } else {
        PRESS_HOTKEY
    };
    body(prompt, CANCEL_HINT)
}

fn body(line: &str, status: &str) -> String {
    format!("<b>{}</b>\n{status}", escape(line))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
