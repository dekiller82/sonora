//! Lets heavy work in the background give way to playback.

use sonora_media::source::MediaSource;
use std::fs::File;
use std::io::{BufReader, Read, Result, Seek, SeekFrom};
use std::path::Path;
use std::sync::Mutex;

/// Lowers the priority of this thread only. It still gets all the time that nothing else needs.
pub fn low_priority() {
    // SAFETY: these calls take plain numbers and change only the calling thread.
    #[cfg(target_os = "linux")]
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 15); // On Linux, 0 is the thread and not the process.
    }
    #[cfg(target_os = "macos")]
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_LOWEST};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_LOWEST);
    }
}

/// How much one song reads before the next one gets its turn.
const TURN: usize = 4 << 20;
static TURNS: Mutex<()> = Mutex::new(());

/// A file that is read in large pieces, one piece at a time over all files. Many songs at once would
/// otherwise make a hard disk jump between them, which is slower than one after the other.
pub struct Paced(BufReader<Turn>);

struct Turn(File);

impl Read for Turn {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let _turn = TURNS.lock().unwrap_or_else(|e| e.into_inner());
        self.0.read(buf)
    }
}

impl Paced {
    pub fn open(path: &Path) -> Result<Self> {
        let file = File::open(path)?;
        let size = file.metadata()?.len().clamp(1, TURN as u64) as usize;
        Ok(Self(BufReader::with_capacity(size, Turn(file))))
    }
}

impl Read for Paced {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.0.read(buf)
    }
}

impl Seek for Paced {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        // Stays within what was read already where possible.
        if let SeekFrom::Start(at) = to {
            let now = self.0.stream_position()?;
            self.0.seek_relative(at as i64 - now as i64)?;
            return Ok(at);
        }
        self.0.seek(to)
    }
}

impl Seek for Turn {
    fn seek(&mut self, to: SeekFrom) -> Result<u64> {
        self.0.seek(to)
    }
}

impl MediaSource for Paced {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        self.0.get_ref().0.metadata().ok().map(|m| m.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_paced_file_reads_and_jumps_like_any_other() {
        let path = std::env::temp_dir().join(format!("sonora-paced-{}", crate::random_hex(8)));
        let bytes: Vec<u8> = (0..TURN * 2 + 1000).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &bytes).unwrap();
        let mut f = Paced::open(&path).unwrap();
        for at in [0, 100, 50, TURN - 10, TURN + 5, TURN * 2 + 990, 3] {
            f.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut b = [0; 10];
            f.read_exact(&mut b).unwrap();
            assert_eq!(b, bytes[at..at + 10]);
        }
        assert_eq!(f.seek(SeekFrom::End(-5)).unwrap(), bytes.len() as u64 - 5);
        let mut rest = vec![];
        f.read_to_end(&mut rest).unwrap();
        assert_eq!(rest, bytes[bytes.len() - 5..]);
        std::fs::remove_file(path).unwrap();
    }
}
