//! Single-instance guard: two processes would overwrite each other's `feeds.json`.

use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};

use suite_platform::{FileLock, PlatformError};
use tracing::warn;

const SHOW_REQUEST: &[u8] = b"show";

/// Held for the whole process lifetime; dropping it releases the lock.
pub struct InstanceGuard {
    _lock: FileLock,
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
pub fn claim(data_dir: &Path) -> Result<InstanceClaim, PlatformError> {
    let lock = match FileLock::try_acquire(&data_dir.join("instance.lock")) {
        Ok(lock) => lock,
        Err(PlatformError::LockBusy(_)) => return Ok(InstanceClaim::AlreadyRunning),
        Err(err) => return Err(err),
    };
    // Holding the lock, any leftover socket belongs to a dead process.
    let path = socket_path(data_dir);
    let _ = std::fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path)
        .and_then(|socket| socket.set_nonblocking(true).map(|()| socket))
        .map_err(|err| warn!("Richieste di altre istanze non disponibili: {err}"))
        .ok();
    Ok(InstanceClaim::Primary(InstanceGuard {
        _lock: lock,
        socket,
    }))
}

/// Ask the running instance to show its window.
pub fn request_show(data_dir: &Path) -> std::io::Result<()> {
    let socket = UnixDatagram::unbound()?;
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
pub async fn next_show_request(socket: &tokio::net::UnixDatagram) -> std::io::Result<()> {
    let mut buf = [0u8; 16];
    loop {
        let len = socket.recv(&mut buf).await?;
        if &buf[..len] == SHOW_REQUEST {
            return Ok(());
        }
    }
}
