//! Single-instance guard: two processes would overwrite each other's `feeds.json`.

use std::fs::{File, TryLockError};
use std::io;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use tracing::warn;

const SHOW_REQUEST: &[u8] = b"show";

/// Held for the whole process lifetime; dropping it releases the lock.
pub struct InstanceGuard {
    _lock: Option<File>,
    socket: Option<UnixDatagram>,
}

pub enum InstanceClaim {
    Primary(InstanceGuard),
    /// Another process owns the data directory.
    AlreadyRunning,
}

fn socket_path(data_dir: &Path) -> PathBuf {
    data_dir.join("instance.sock")
}

/// Try to become the only instance working on `data_dir`.
pub fn claim(data_dir: &Path) -> InstanceClaim {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(data_dir.join("instance.lock"))
        .map_err(TryLockError::Error)
        .and_then(|file| file.try_lock().map(|()| file));
    let lock = match lock {
        Ok(file) => Some(file),
        Err(TryLockError::WouldBlock) => return InstanceClaim::AlreadyRunning,
        // Read-only folder or filesystem without locks: better unguarded than unusable.
        Err(TryLockError::Error(err)) => {
            warn!("Controllo istanza unica non disponibile: {err}");
            None
        }
    };
    // With the lock held, any leftover socket belongs to a dead process.
    let socket = lock.as_ref().and_then(|_| {
        let path = socket_path(data_dir);
        let _ = std::fs::remove_file(&path);
        UnixDatagram::bind(&path)
            .and_then(|socket| socket.set_nonblocking(true).map(|()| socket))
            .map_err(|err| warn!("Richieste di altre istanze non disponibili: {err}"))
            .ok()
    });
    InstanceClaim::Primary(InstanceGuard {
        _lock: lock,
        socket,
    })
}

/// Ask the running instance to show its window.
pub fn request_show(data_dir: &Path) -> io::Result<()> {
    let socket = UnixDatagram::unbound()?;
    // A frozen instance with a full queue must not freeze this one too.
    socket.set_nonblocking(true)?;
    socket.send_to(SHOW_REQUEST, socket_path(data_dir))?;
    Ok(())
}

impl InstanceGuard {
    /// Take the listening socket. Must be converted inside a Tokio runtime.
    pub fn take_socket(&mut self) -> Option<UnixDatagram> {
        self.socket.take()
    }
}

/// Wait for the next "show window" request.
pub async fn next_show_request(socket: &tokio::net::UnixDatagram) -> io::Result<()> {
    let mut buf = [0u8; 16];
    loop {
        let len = socket.recv(&mut buf).await?;
        if &buf[..len] == SHOW_REQUEST {
            return Ok(());
        }
    }
}
