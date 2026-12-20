use rustix::fs::{Mode, OFlags, open};
use std::{io::Read, path::Path};

/// Reject oversized files before allocation and cap the read itself in case
/// the file grows or reports an inaccurate size. One extra byte detects overflow.
pub(super) fn read_bounded(path: &Path, bound: usize) -> std::io::Result<Option<Vec<u8>>> {
    // NONBLOCK avoids waiting for a FIFO writer before we can check the type.
    let file = std::fs::File::from(open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    read_open_file(file, bound)
}

pub(super) fn read_open_file(
    file: std::fs::File,
    bound: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "expected a regular cache file",
        ));
    }
    let len = metadata.len();
    if len > bound as u64 {
        return Ok(None);
    }
    let mut raw = Vec::with_capacity(len as usize);
    file.take((bound as u64).saturating_add(1))
        .read_to_end(&mut raw)?;
    Ok((raw.len() <= bound).then_some(raw))
}
