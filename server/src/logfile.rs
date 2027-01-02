//! The server's log file, which the web UI reads back.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Size at which the log starts over, keeping the previous file as `.1`.
const MAX_BYTES: u64 = 10 * 1024 * 1024;

/// An append-only file that is replaced before it grows past a limit.
pub struct RotatingFile {
    path: PathBuf,
    file: File,
    written: u64,
    max_bytes: u64,
}

impl RotatingFile {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::with_limit(path, MAX_BYTES)
    }

    fn with_limit(path: &Path, max_bytes: u64) -> io::Result<Self> {
        let file = Self::append_to(path)?;
        let written = file.metadata()?.len();
        Ok(Self {
            path: path.to_owned(),
            file,
            written,
            max_bytes,
        })
    }

    fn append_to(path: &Path) -> io::Result<File> {
        OpenOptions::new().create(true).append(true).open(path)
    }

    fn rotate(&mut self) {
        let mut previous = self.path.clone().into_os_string();
        previous.push(".1");
        // Windows does not rename over an existing file.
        let _ = std::fs::remove_file(&previous);
        let rotated = std::fs::rename(&self.path, &previous)
            .and_then(|()| Self::append_to(&self.path))
            .map(|file| self.file = file);
        if let Err(e) = rotated {
            // This cannot go through the logger, which is writing right now.
            eprintln!("cannot rotate {}: {e}", self.path.display());
        }
        // After a failure, try again once as much has been written.
        self.written = 0;
    }
}

impl Write for RotatingFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.written > 0 && self.written + buf.len() as u64 > self.max_bytes {
            self.rotate();
        }
        let n = self.file.write(buf)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_over_at_the_limit_and_keeps_one_previous_file() {
        let dir = std::env::temp_dir().join(format!("sonium-log-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("sonium.log");
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();

        std::fs::write(&path, "old\n").unwrap();
        let mut log = RotatingFile::with_limit(&path, 8).unwrap();
        log.write_all(b"one\n").unwrap();
        assert_eq!(read("sonium.log"), "old\none\n");
        log.write_all(b"two\n").unwrap();
        log.write_all(b"three\n").unwrap();
        assert_eq!(read("sonium.log"), "three\n");
        assert_eq!(read("sonium.log.1"), "two\n");
        drop(log);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
