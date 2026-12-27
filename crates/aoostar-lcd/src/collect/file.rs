//! Small local inputs. Inspect the opened descriptor before consuming any bytes.
use std::fs::File;
use std::io::Read;
use std::path::Path;

use rustix::fs::{CWD, FileType, Mode, OFlags, fstat, openat};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    Regular,
    Private,
}

pub(super) fn read_regular_bounded(
    path: &Path,
    id: &str,
    limit: usize,
    access: Access,
) -> Result<Vec<u8>, String> {
    let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    let fd = openat(CWD, path, flags, Mode::empty()).map_err(|err| {
        if err == rustix::io::Errno::NOENT {
            format!("{id}: missing")
        } else if err == rustix::io::Errno::LOOP {
            format!("{id}: symlink rejected")
        } else if err == rustix::io::Errno::ACCESS || err == rustix::io::Errno::PERM {
            format!("{id}: permission denied")
        } else {
            format!("{id}: open failed")
        }
    })?;
    let stat = fstat(&fd).map_err(|_| format!("{id}: stat failed"))?;
    if FileType::from_raw_mode(stat.st_mode) != FileType::RegularFile {
        return Err(format!("{id}: not a regular file"));
    }
    if access == Access::Private
        && (stat.st_uid != rustix::process::geteuid().as_raw()
            || !matches!(stat.st_mode & 0o7777, 0o400 | 0o600))
    {
        return Err(format!(
            "{id}: expected owner-only mode 0400 or 0600 and service user ownership"
        ));
    }
    let file = File::from(fd);
    let mut buf = Vec::new();
    file.take((limit + 1) as u64)
        .read_to_end(&mut buf)
        .map_err(|_| format!("{id}: read failed"))?;
    if buf.len() > limit {
        return Err(format!("{id}: file too large"));
    }
    Ok(buf)
}
