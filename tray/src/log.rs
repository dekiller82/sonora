//! The log file, for a program without a terminal. It starts over before it gets big, and keeps the last one.

use anyhow::{Context, Result};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

const MOST: u64 = 1 << 20;

pub struct File {
    file: std::fs::File,
    size: u64,
    path: PathBuf,
}

impl File {
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::File::options().create(true).append(true).open(path).with_context(|| format!("Cannot write {}", path.display()))?;
        Ok(Self { size: file.metadata()?.len(), file, path: path.into() })
    }
}

impl Write for File {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        if self.size >= MOST {
            self.size = 0; // also when it fails, so that it is not tried again for every line
            std::fs::rename(&self.path, self.path.with_extension("old.log"))?;
            self.file = std::fs::File::options().create(true).append(true).open(&self.path)?;
        }
        let n = self.file.write(b)?;
        self.size += n as u64;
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
    fn starts_over_when_full() {
        let path = std::env::temp_dir().join(format!("sonora-log-{}.log", std::process::id()));
        let mut f = File::open(&path).unwrap();
        f.write_all(&vec![b'a'; MOST as usize]).unwrap();
        f.write_all(b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        let old = path.with_extension("old.log");
        assert_eq!(std::fs::metadata(&old).unwrap().len(), MOST);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_file(old).unwrap();
    }
}
