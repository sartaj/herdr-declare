//! 6.1 single instance. The lock file is opened WITHOUT truncation: a second instance must still be
//! able to read the holder's pid.
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;

pub enum Acquire {
    Got(File),
    Held(Option<u32>),
}

fn read_pid(f: &mut File) -> Option<u32> {
    let mut s = String::new();
    f.seek(SeekFrom::Start(0)).ok()?;
    f.read_to_string(&mut s).ok()?;
    s.trim().parse().ok()
}

pub fn acquire(path: &Path) -> std::io::Result<Acquire> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut f = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)?;
    match f.try_lock() {
        Ok(()) => {
            f.set_len(0)?;
            f.seek(SeekFrom::Start(0))?;
            f.write_all(format!("{}\n", std::process::id()).as_bytes())?;
            Ok(Acquire::Got(f))
        }
        Err(TryLockError::WouldBlock) => Ok(Acquire::Held(read_pid(&mut f))),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// `Some(pid)` (pid 0 if unreadable) while a live runner holds the lock, else `None`. Creates nothing.
pub fn status(path: &Path) -> Option<u32> {
    let mut f = OpenOptions::new().read(true).open(path).ok()?;
    match f.try_lock_shared() {
        Ok(()) => {
            let _ = f.unlock();
            None
        }
        Err(TryLockError::WouldBlock) => Some(read_pid(&mut f).unwrap_or(0)),
        Err(TryLockError::Error(_)) => None,
    }
}
