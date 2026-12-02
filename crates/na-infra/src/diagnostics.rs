//! Rotating file logging (5 MiB x 3 backups) and bounded log tail reader.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::EnvFilter;
use tracing_subscriber::fmt::MakeWriter;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const BACKUP_COUNT: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTail {
    pub path: String,
    pub lines: Vec<String>,
}

/// Return the last `max_lines` (clamped to `20..=1000`) from `path` without loading the whole file.
pub fn read_log_tail(path: &Path, max_lines: usize) -> LogTail {
    let limit = max_lines.clamp(20, 1000);
    let path_str = path.display().to_string();
    let Ok(file) = File::open(path) else {
        return LogTail {
            path: path_str,
            lines: Vec::new(),
        };
    };

    let mut reader = BufReader::new(file);
    let mut ring: VecDeque<String> = VecDeque::with_capacity(limit);
    let mut buf = Vec::new();
    loop {
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(_) => {
                while matches!(buf.last(), Some(b'\n' | b'\r')) {
                    buf.pop();
                }
                let line = String::from_utf8_lossy(&buf).into_owned();
                if ring.len() >= limit {
                    ring.pop_front();
                }
                ring.push_back(line);
            }
            Err(_) => break,
        }
    }

    LogTail {
        path: path_str,
        lines: ring.into_iter().collect(),
    }
}

struct RotatingFileInner {
    path: PathBuf,
    file: Option<File>,
    size: u64,
}

impl RotatingFileInner {
    fn open(path: PathBuf) -> Self {
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .ok();
        Self { path, file, size }
    }

    fn rotate(&mut self) {
        self.file = None;
        for idx in (1..=BACKUP_COUNT).rev() {
            let dst = PathBuf::from(format!("{}.{idx}", self.path.display()));
            let src = if idx == 1 {
                self.path.clone()
            } else {
                PathBuf::from(format!("{}.{}", self.path.display(), idx - 1))
            };
            if src.exists() {
                let _ = fs::rename(&src, &dst);
            }
        }
        self.file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.path)
            .ok();
        self.size = 0;
    }

    fn write_bytes(&mut self, data: &[u8]) {
        if self.size + data.len() as u64 > MAX_LOG_BYTES {
            self.rotate();
        }
        if let Some(file) = self.file.as_mut()
            && file.write_all(data).is_ok()
        {
            self.size += data.len() as u64;
        }
    }
}

#[derive(Clone)]
struct RotatingFileMakeWriter(Arc<Mutex<RotatingFileInner>>);

struct RotatingWriterGuard(Arc<Mutex<RotatingFileInner>>);

impl Write for RotatingWriterGuard {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Ok(mut guard) = self.0.lock() {
            guard.write_bytes(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Ok(mut guard) = self.0.lock()
            && let Some(f) = guard.file.as_mut()
        {
            let _ = f.flush();
        }
        Ok(())
    }
}

impl<'a> MakeWriter<'a> for RotatingFileMakeWriter {
    type Writer = RotatingWriterGuard;

    fn make_writer(&'a self) -> Self::Writer {
        RotatingWriterGuard(Arc::clone(&self.0))
    }
}

/// Initialize rotating file logging to `log_file` respecting `NEWS_AGGREGATOR_LOG_LEVEL`.
pub fn init_logging(log_file: PathBuf) {
    let level = std::env::var("NEWS_AGGREGATOR_LOG_LEVEL")
        .unwrap_or_else(|_| "INFO".to_string())
        .to_ascii_lowercase();
    // Accept the level names used by earlier releases.
    let level = match level.as_str() {
        "warning" => "warn",
        "critical" => "error",
        other => other,
    };
    let filter = EnvFilter::try_new(format!(
        "{level},reqwest=warn,hyper=warn,zbus=warn,iced=warn,wgpu=warn,naga=warn"
    ))
    .unwrap_or_else(|_| EnvFilter::new("info"));

    let writer = RotatingFileMakeWriter(Arc::new(Mutex::new(RotatingFileInner::open(log_file))));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_writer(writer)
        .try_init();
}
