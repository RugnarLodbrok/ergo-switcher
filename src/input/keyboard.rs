use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io;
use std::os::fd::AsFd;
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime};

use evdev::{EventType, InputEvent, KeyCode, SynchronizationCode, raw_stream::RawDevice};

use super::is_shift;
use super::keyboard_reader::Reader;
use crate::hold::HoldDetector;
use crate::hotkeys::Modifiers;
use crate::input_events::{InputEventSender, KeyboardId};

struct Keyboard {
    path: PathBuf,
    generation: u64,
    connection: Option<Connection>,
    held: BTreeSet<u16>,
    ignore_through: Option<SystemTime>,
}

struct Connection {
    // Join the reader and close its duplicate before closing the device.
    _reader: Option<Reader>,
    device: Box<dyn Source>,
}

impl Keyboard {
    fn is_grabbed(&self) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|connection| connection.device.is_grabbed())
    }

    fn ungrab(&mut self) -> io::Result<()> {
        let Some(connection) = &mut self.connection else {
            return Ok(());
        };
        if !connection.device.is_grabbed() {
            return Ok(());
        }
        match connection.device.ungrab() {
            Ok(()) => {
                log::debug!("UNGRAB {}", self.path.display());
                Ok(())
            }
            Err(error) => {
                log::error!("UNGRAB {}: {error}", self.path.display());
                Err(error)
            }
        }
    }
}

pub(super) trait Source {
    fn keys(&self) -> io::Result<BTreeSet<u16>>;
    fn send(&mut self, events: &[InputEvent]) -> io::Result<()>;
    fn grab(&mut self) -> io::Result<()>;
    fn ungrab(&mut self) -> io::Result<()>;
    fn is_grabbed(&self) -> bool;
}

impl Source for RawDevice {
    fn keys(&self) -> io::Result<BTreeSet<u16>> {
        Ok(self.get_key_state()?.iter().map(|key| key.0).collect())
    }

    fn send(&mut self, events: &[InputEvent]) -> io::Result<()> {
        self.send_events(events)
    }

    fn grab(&mut self) -> io::Result<()> {
        RawDevice::grab(self)
    }

    fn ungrab(&mut self) -> io::Result<()> {
        RawDevice::ungrab(self)
    }

    fn is_grabbed(&self) -> bool {
        RawDevice::is_grabbed(self)
    }
}

#[derive(Default)]
pub(super) struct KeyboardInput {
    keyboards: Vec<Keyboard>,
    holds: HoldDetector,
    sender: Option<InputEventSender>,
}

impl KeyboardInput {
    pub(super) fn open(&mut self, path: PathBuf, sender: &InputEventSender) -> io::Result<()> {
        let id = KeyboardId::initial(self.keyboards.len());
        let (connection, held) = open_connection(&path, id, sender)?;
        self.holds.snapshot(id.index, &held, Instant::now());
        self.keyboards.push(Keyboard {
            path,
            generation: id.generation,
            connection: Some(connection),
            held,
            ignore_through: None,
        });
        self.sender = Some(sender.clone());
        Ok(())
    }

    pub(super) fn is_current(&self, id: KeyboardId) -> bool {
        self.keyboards.get(id.index).is_some_and(|keyboard| {
            keyboard.generation == id.generation && keyboard.connection.is_some()
        })
    }

    pub(super) fn is_stale(&self, index: usize, event: InputEvent) -> bool {
        self.keyboards[index]
            .ignore_through
            .is_some_and(|cutoff| event.timestamp() <= cutoff)
    }

    pub(super) fn clear_event_cutoff(&mut self, index: usize) {
        self.keyboards[index].ignore_through = None;
    }

    fn track_key(&mut self, index: usize, event: InputEvent) {
        let keyboard = &mut self.keyboards[index];
        let key = KeyCode::new(event.code());
        let value = event.value();
        log::trace!(
            "EVDEV {} {key:?} value={value} kernel_time={:?} grabbed={}",
            keyboard.path.display(),
            event.timestamp(),
            keyboard.is_grabbed()
        );
        match value {
            0 => {
                keyboard.held.remove(&key.0);
            }
            1 | 2 => {
                keyboard.held.insert(key.0);
            }
            _ => {}
        }
    }

    pub(super) fn write_source(
        &mut self,
        index: usize,
        key: KeyCode,
        value: i32,
    ) -> io::Result<()> {
        let keyboard = &mut self.keyboards[index];
        let Some(connection) = &mut keyboard.connection else {
            return Ok(());
        };
        log::trace!(
            "SOURCE_WRITE attempt {} {key:?} value={value} grabbed={}",
            keyboard.path.display(),
            connection.device.is_grabbed()
        );
        let result = connection.device.send(&[
            InputEvent::new(EventType::KEY.0, key.0, value),
            InputEvent::new(
                EventType::SYNCHRONIZATION.0,
                SynchronizationCode::SYN_REPORT.0,
                0,
            ),
        ]);
        log::trace!(
            "SOURCE_WRITE result {} {key:?} value={value}: {result:?}",
            keyboard.path.display()
        );
        result?;
        self.holds.update(index, key.0, value, Instant::now());
        let keyboard = &mut self.keyboards[index];
        if value == 0 {
            keyboard.held.remove(&key.0);
        } else {
            keyboard.held.insert(key.0);
        }
        Ok(())
    }

    pub(super) fn has_shortcut_modifier(&self) -> bool {
        self.keyboards.iter().any(|keyboard| {
            keyboard.held.iter().any(|&code| {
                matches!(
                    KeyCode::new(code),
                    KeyCode::KEY_LEFTCTRL
                        | KeyCode::KEY_RIGHTCTRL
                        | KeyCode::KEY_LEFTALT
                        | KeyCode::KEY_RIGHTALT
                        | KeyCode::KEY_LEFTMETA
                        | KeyCode::KEY_RIGHTMETA
                )
            })
        })
    }

    pub(super) fn len(&self) -> usize {
        self.keyboards.len()
    }

    pub(super) fn path(&self, index: usize) -> &Path {
        &self.keyboards[index].path
    }

    pub(super) fn held_keys(&self) -> impl Iterator<Item = (usize, u16)> + '_ {
        self.keyboards
            .iter()
            .enumerate()
            .flat_map(|(index, keyboard)| keyboard.held.iter().map(move |&code| (index, code)))
    }

    pub(super) fn modifiers(&self) -> Modifiers {
        self.held_keys()
            .fold(Modifiers::default(), |held, (_, code)| {
                held.union(Modifiers::for_key(KeyCode::new(code)))
            })
    }

    pub(super) fn is_key_held(&self, index: usize, code: u16) -> bool {
        self.keyboards[index].held.contains(&code)
    }

    pub(super) fn all_released(&self) -> bool {
        self.keyboards
            .iter()
            .all(|keyboard| keyboard.held.is_empty())
    }

    pub(super) fn is_grabbed(&self, index: usize) -> bool {
        self.keyboards[index].is_grabbed()
    }

    pub(super) fn has_connections(&self) -> bool {
        self.keyboards
            .iter()
            .any(|keyboard| keyboard.connection.is_some())
    }

    #[cfg(test)]
    pub(super) fn is_any_grabbed(&self) -> bool {
        self.keyboards.iter().any(Keyboard::is_grabbed)
    }

    pub(super) fn hold_deadline(&self) -> Option<Instant> {
        self.holds.deadline()
    }

    pub(super) fn expire_holds(&mut self, now: Instant) -> bool {
        self.holds.expire(now)
    }

    pub(super) fn update(&mut self, index: usize, event: InputEvent, now: Instant) -> bool {
        self.holds.update(index, event.code(), event.value(), now);
        self.track_key(index, event);
        event.value() == 2 && !is_shift(KeyCode::new(event.code()))
    }

    pub(super) fn snapshot(&mut self, index: usize) -> io::Result<&BTreeSet<u16>> {
        let keyboard = &mut self.keyboards[index];
        if let Some(connection) = &keyboard.connection {
            keyboard.held = connection.device.keys()?;
        }
        self.holds.snapshot(index, &keyboard.held, Instant::now());
        Ok(&keyboard.held)
    }

    pub(super) fn grab(&mut self, index: usize) -> io::Result<()> {
        let keyboard = &mut self.keyboards[index];
        if let Some(connection) = &mut keyboard.connection {
            connection.device.grab()?;
            log::debug!("GRAB {}", keyboard.path.display());
        }
        Ok(())
    }

    pub(super) fn ungrab(&mut self) -> io::Result<()> {
        let mut error = None;
        for keyboard in &mut self.keyboards {
            if let Err(err) = keyboard.ungrab() {
                error.get_or_insert(err);
            }
        }
        error.map_or(Ok(()), Err)
    }

    pub(super) fn finish_recording(&mut self) -> bool {
        let mut failed = Vec::new();
        for index in 0..self.len() {
            if self.is_grabbed(index) {
                self.release_recording_keys(index);
                // Discard queued recording input and injected releases after returning to normal input.
                self.keyboards[index].ignore_through = Some(SystemTime::now());
                if self.keyboards[index].ungrab().is_err() {
                    failed.push(index);
                }
            }
        }
        self.recover_after_ungrab(failed)
    }

    fn release_recording_keys(&mut self, index: usize) {
        if let Err(error) = self.snapshot(index) {
            log::warn!("SNAPSHOT {}: {error}", self.path(index).display());
        }
        for code in self.keyboards[index].held.clone() {
            let key = KeyCode::new(code);
            if let Err(error) = self.write_source(index, key, 0) {
                log::warn!("RELEASE {} {key:?}: {error}", self.path(index).display());
            }
        }
    }

    pub(super) fn recover_after_ungrab(&mut self, failed: Vec<usize>) -> bool {
        let sender = self.sender.clone();
        let mut is_restored = true;
        for index in failed {
            let result = self.reopen(index, |path, id| {
                let sender = sender
                    .as_ref()
                    .ok_or_else(|| io::Error::other("Keyboard reader channel unavailable"))?;
                open_connection(path, id, sender)
            });
            if let Err(error) = result {
                is_restored = false;
                log::error!("REOPEN {}: {error}", self.path(index).display());
            }
        }
        is_restored
    }

    fn reopen(
        &mut self,
        index: usize,
        open: impl FnOnce(&Path, KeyboardId) -> io::Result<(Connection, BTreeSet<u16>)>,
    ) -> io::Result<()> {
        let keyboard = &mut self.keyboards[index];
        keyboard.generation += 1;
        drop(keyboard.connection.take());
        keyboard.held.clear();
        keyboard.ignore_through = None;
        self.holds.snapshot(index, &keyboard.held, Instant::now());
        let id = KeyboardId {
            index,
            generation: keyboard.generation,
        };
        let (connection, held) = open(&keyboard.path, id)?;
        self.holds.snapshot(index, &held, Instant::now());
        keyboard.connection = Some(connection);
        keyboard.held = held;
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn from_sources(sources: Vec<(PathBuf, Box<dyn Source>, BTreeSet<u16>)>) -> Self {
        let mut input = Self::default();
        for (path, device, held) in sources {
            input.holds.snapshot(input.len(), &held, Instant::now());
            input.keyboards.push(Keyboard {
                path,
                generation: 0,
                connection: Some(Connection {
                    _reader: None,
                    device,
                }),
                held,
                ignore_through: None,
            });
        }
        input
    }
}

fn open_connection(
    path: &Path,
    id: KeyboardId,
    sender: &InputEventSender,
) -> io::Result<(Connection, BTreeSet<u16>)> {
    let device = open_device(path)?;
    let held = device.keys()?;
    log::debug!("OPEN {} {:?}", path.display(), device.name());
    log::trace!("OPEN {} held={held:?}", path.display());
    let reader = RawDevice::from_fd(device.as_fd().try_clone_to_owned()?)?;
    let reader = Reader::start(reader, path, id, sender.clone())?;
    Ok((
        Connection {
            _reader: Some(reader),
            device: Box::new(device),
        },
        held,
    ))
}

fn open_device(path: &Path) -> io::Result<RawDevice> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .inspect_err(|error| {
            log::warn!("{} requires read/write access: {error}", path.display());
        })?;
    RawDevice::try_from(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::keyboard_reader::wait_for_input;
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::time::Duration;

    struct TestSource {
        _fd: UnixStream,
    }

    impl Source for TestSource {
        fn keys(&self) -> io::Result<BTreeSet<u16>> {
            Ok(BTreeSet::new())
        }

        fn send(&mut self, _: &[InputEvent]) -> io::Result<()> {
            unreachable!()
        }

        fn grab(&mut self) -> io::Result<()> {
            unreachable!()
        }

        fn ungrab(&mut self) -> io::Result<()> {
            unreachable!()
        }

        fn is_grabbed(&self) -> bool {
            false
        }
    }

    #[test]
    fn reopen_wakes_idle_reader_and_closes_both_descriptors_before_opening() {
        let (device, mut peer) = UnixStream::pair().unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let reader_device = device.try_clone().unwrap();
        let reader = Reader::spawn("idle keyboard reader".into(), move |stop| {
            assert!(!wait_for_input(reader_device.as_fd(), &stop).unwrap());
        })
        .unwrap();
        let old = KeyboardId::initial(0);
        let current = KeyboardId {
            index: 0,
            generation: 1,
        };
        let mut input = KeyboardInput::from_sources(vec![(
            PathBuf::from("keyboard"),
            Box::new(TestSource { _fd: device }),
            BTreeSet::from([KeyCode::KEY_LEFTALT.0]),
        )]);
        input.keyboards[0].connection.as_mut().unwrap()._reader = Some(reader);
        assert!(input.is_current(old));

        let held = BTreeSet::from([KeyCode::KEY_A.0]);
        input
            .reopen(0, |path, id| {
                assert_eq!(path, Path::new("keyboard"));
                assert_eq!(id, current);
                assert_eq!(peer.read(&mut [0]).unwrap(), 0);
                let (device, _) = UnixStream::pair()?;
                Ok((
                    Connection {
                        _reader: None,
                        device: Box::new(TestSource { _fd: device }),
                    },
                    held.clone(),
                ))
            })
            .unwrap();
        assert!(!input.is_current(old));
        assert!(input.is_current(current));
        assert_eq!(input.keyboards[0].held, held);

        assert!(
            input
                .reopen(0, |_, _| Err(io::ErrorKind::NotFound.into()))
                .is_err()
        );
        assert!(!input.is_current(current));
        assert!(!input.has_connections());
        assert!(input.all_released());
    }
}
