use std::io;
use std::os::fd::{AsFd, AsRawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::thread::{self, JoinHandle};
use std::time::Instant;

use evdev::raw_stream::RawDevice;
use nix::errno::Errno;
use nix::fcntl::{FcntlArg, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};

use super::is_disconnection;
use crate::input_events::{InputEventMessage, InputEventSender, KeyboardId};

pub(super) struct Reader {
    stop: Option<UnixStream>,
    worker: Option<JoinHandle<()>>,
}

impl Reader {
    pub(super) fn start(
        mut device: RawDevice,
        path: &Path,
        id: KeyboardId,
        sender: InputEventSender,
    ) -> io::Result<Self> {
        let fd = device.as_raw_fd();
        // State snapshots can drain pending key events between poll and read.
        let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
        fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        let path = path.to_owned();
        Self::spawn(format!("input-{}", path.display()), move |stop| {
            if let Err(error) = read_events(&mut device, &stop, id, &sender) {
                let message = if is_disconnection(&error) {
                    InputEventMessage::DeviceDisconnected(id, Instant::now())
                } else {
                    InputEventMessage::KeyboardReadError(
                        id,
                        io::Error::new(error.kind(), format!("{}: {error}", path.display())),
                    )
                };
                sender.send(message);
            }
        })
    }

    pub(super) fn spawn(
        name: String,
        read: impl FnOnce(UnixStream) + Send + 'static,
    ) -> io::Result<Self> {
        let (stop, wake) = UnixStream::pair()?;
        let worker = thread::Builder::new()
            .name(name)
            .spawn(move || read(wake))?;
        Ok(Self {
            stop: Some(stop),
            worker: Some(worker),
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(worker) = self.worker.take()
            && worker.join().is_err()
        {
            log::error!("Keyboard reader panicked");
        }
    }
}

fn read_events(
    device: &mut RawDevice,
    stop: &UnixStream,
    id: KeyboardId,
    sender: &InputEventSender,
) -> io::Result<()> {
    while wait_for_input(device.as_fd(), stop)? {
        match device.fetch_events() {
            Ok(events) => {
                for event in events {
                    if !sender.send(InputEventMessage::Keyboard(id, event)) {
                        return Ok(());
                    }
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock
                ) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(super) fn wait_for_input(
    input: std::os::fd::BorrowedFd<'_>,
    stop: &UnixStream,
) -> io::Result<bool> {
    let mut fds = [
        PollFd::new(stop.as_fd(), PollFlags::POLLIN),
        PollFd::new(input, PollFlags::POLLIN),
    ];
    loop {
        match poll(&mut fds, PollTimeout::NONE) {
            Ok(_) => return Ok(fds[0].revents() == Some(PollFlags::empty())),
            Err(Errno::EINTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}
