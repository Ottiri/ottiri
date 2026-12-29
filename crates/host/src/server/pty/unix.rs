use super::super::orphans::Group;
use super::{Ends, Running};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};

/// The programs hear a signal, and the output ends when the last of them has closed it.
pub(in super::super) const CLOSING_HANGS_UP: bool = false;

/// A descriptor of the master's open file.
pub(in super::super) type Direct = OwnedFd;

pub(in super::super) struct Child(Box<dyn portable_pty::Child + Send + Sync>);

impl Child {
    pub fn id(&self) -> Option<u32> {
        self.0.process_id()
    }

    pub fn wait(&mut self) -> io::Result<i32> {
        self.0.wait().map(|status| status.exit_code() as i32)
    }
}

pub(in super::super) struct Master(Box<dyn MasterPty + Send>);

impl Master {
    pub fn resize(&self, cols: u16, rows: u16) -> Result<(), String> {
        self.0.resize(size(cols, rows)).map_err(|e| e.to_string())
    }

    #[cfg(test)]
    pub fn size(&self) -> (u16, u16) {
        let size = self.0.get_size().unwrap();
        (size.cols, size.rows)
    }

    /// The group of the job in the foreground.
    pub fn foreground(&self) -> Option<Group> {
        self.0.process_group_leader()
    }

    /// Both directions, once.
    pub fn ends(&mut self) -> Result<Ends, String> {
        let reader = self.0.try_clone_reader();
        let reader = reader.map_err(|e| format!("failed to clone PTY reader: {e}"))?;
        let writer = self.0.take_writer();
        let writer = writer.map_err(|e| format!("failed to take PTY writer: {e}"))?;
        let direct = self.0.as_raw_fd().and_then(|fd| {
            // SAFETY: the master is open for as long as this borrow; the clone is owned.
            let fd = unsafe { BorrowedFd::borrow_raw(fd) };
            fd.try_clone_to_owned().ok()
        });
        Ok(Ends {
            reader,
            writer,
            direct,
        })
    }
}

/// Start `command` as the leader of a session of its own.
pub(in super::super) fn start(
    command: CommandBuilder,
    (cols, rows): (u16, u16),
) -> Result<Running, String> {
    let pair = native_pty_system()
        .openpty(size(cols, rows))
        .map_err(|e| format!("failed to open PTY: {e}"))?;
    let program = command.get_argv().first().cloned().unwrap_or_default();
    let child = pair.slave.spawn_command(command);
    let child = child.map_err(|e| format!("failed to start {}: {e}", program.display()))?;
    Ok(Running {
        group: child.process_id().map(|pid| pid as i32),
        child: Child(child),
        master: Master(pair.master),
    })
}

/// One `write(2)` with `O_NONBLOCK` set for it.
pub(in super::super) fn write_now(direct: &Direct, data: &[u8]) -> io::Result<usize> {
    let fd = direct.as_raw_fd();
    // SAFETY: `fd` is a descriptor this Terminal owns; `data` is valid for its length.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
            return Err(io::Error::last_os_error());
        }
        let n = libc::write(fd, data.as_ptr().cast(), data.len());
        let err = io::Error::last_os_error();
        libc::fcntl(fd, libc::F_SETFL, flags);
        if n < 0 {
            Err(err)
        } else {
            Ok(n as usize)
        }
    }
}

fn size(cols: u16, rows: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}
