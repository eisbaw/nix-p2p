//! Single-writer LAN state. One newline commits one transaction, including
//! both halves of an eviction. The first record is always an atomic snapshot.
//! Ignore a torn final append and truncate it before the next write.
use super::{MAX_LAN_STATE_BYTES, NarHashKey, StorePath};
use daemon_core::availability::PersistedRegistration;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const MAGIC: &[u8] = b"LAN-state-v1\n";
type Row = (String, String, Option<(String, u64)>);
pub(super) type Changes = Vec<(String, Option<Row>)>;

pub(super) fn row(
    key: NarHashKey,
    path: &StorePath,
    derived: Option<daemon_core::DerivedNar>,
) -> Result<Row, String> {
    Ok((
        key.to_string(),
        path.as_path()
            .to_str()
            .ok_or("non-UTF8 LAN path")?
            .to_owned(),
        derived.map(|d| (d.blake3.to_string(), d.nar_size_uncompressed_nar)),
    ))
}

pub(super) fn read(path: &Path) -> Result<Option<Vec<u8>>, String> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = Vec::new();
    file.take(MAX_LAN_STATE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() > MAX_LAN_STATE_BYTES {
        return Err("LAN state exceeds state byte limit".into());
    }
    Ok(Some(bytes))
}

#[derive(Default)]
pub(super) struct Journal {
    end: usize,
    torn: usize,
    uncertain: bool,
    records: usize,
}

impl Journal {
    pub(super) fn replay(
        &mut self,
        bytes: &[u8],
        limit: usize,
    ) -> Result<Option<BTreeMap<String, PersistedRegistration>>, String> {
        let Some(body) = bytes.strip_prefix(MAGIC) else {
            return Ok(None);
        };
        let mut rows = BTreeMap::new();
        let mut end = MAGIC.len();
        let mut records = 0;
        for line in body.split_inclusive(|b| *b == b'\n') {
            if !line.ends_with(b"\n") {
                break;
            }
            let changes: Changes = serde_json::from_slice(line)
                .map_err(|e| format!("invalid LAN transaction: {e}"))?;
            records += changes.len();
            for (id, value) in changes {
                match value {
                    Some((key, path, digest)) => {
                        let derived = match digest {
                            Some((blake3, size)) => Some(daemon_core::DerivedNar {
                                blake3: blake3.parse().map_err(|_| "invalid LAN digest")?,
                                nar_size_uncompressed_nar: size,
                            }),
                            None => None,
                        };
                        rows.insert(
                            id,
                            PersistedRegistration {
                                key: key.parse().map_err(|_| "invalid LAN NarHash")?,
                                store_path: StorePath::new(path),
                                derived,
                            },
                        );
                    }
                    None => {
                        rows.remove(&id);
                    }
                }
            }
            if rows.len() > super::MAX_LAN_SERVABLE_PATHS {
                return Err("LAN state exceeds path budget".into());
            }
            end += line.len();
        }
        if end == MAGIC.len() || rows.len() > limit {
            return Err("missing or oversized LAN snapshot".into());
        }
        *self = Self {
            end,
            records,
            torn: bytes.len() - end,
            uncertain: false,
        };
        Ok(Some(rows))
    }

    /// The caller holds its state lock and supplies the pre-change rows only
    /// on rollover. Return the number of records actually written.
    pub(super) fn commit(
        &mut self,
        path: &Path,
        changes: Changes,
        live: usize,
        snapshot: impl FnOnce() -> Result<Changes, String>,
    ) -> Result<usize, String> {
        if self.uncertain {
            return Err("LAN journal commit uncertain, reopen before writing".into());
        }
        if self.end != 0
            && std::fs::metadata(path).map_err(|e| e.to_string())?.len()
                != (self.end + self.torn) as u64
        {
            return Err("unexpected LAN journal length".into());
        }
        let mut bytes = serde_json::to_vec(&changes).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        if self.end == 0
            || self.end + bytes.len() > MAX_LAN_STATE_BYTES
            || self.records > 2 * live + 128
        {
            let mut rows: BTreeMap<_, _> = snapshot()?.into_iter().collect();
            for (id, value) in changes {
                if value.is_some() {
                    rows.insert(id, value);
                } else {
                    rows.remove(&id);
                }
            }
            return self.replace(path, rows.into_iter().collect());
        }
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(path)
            .map_err(|e| e.to_string())?;
        let len = file.metadata().map_err(|e| e.to_string())?.len();
        if len != (self.end + self.torn) as u64 {
            return Err("unexpected LAN journal length".into());
        }
        if self.torn != 0 {
            file.set_len(self.end as u64).map_err(|e| e.to_string())?;
            self.torn = 0;
        }
        if let Err(e) = file.write_all(&bytes).and_then(|_| file.sync_data()) {
            self.uncertain = true;
            file.set_len(self.end as u64)
                .and_then(|_| file.sync_data())
                .map_err(|rollback| {
                    format!("LAN append failed: {e}, rollback failed: {rollback}")
                })?;
            self.uncertain = false;
            return Err(e.to_string());
        }
        self.end += bytes.len();
        self.records += changes.len();
        Ok(changes.len())
    }

    pub(super) fn replace(&mut self, path: &Path, rows: Changes) -> Result<usize, String> {
        let mut bytes = MAGIC.to_vec();
        serde_json::to_writer(&mut bytes, &rows).map_err(|e| e.to_string())?;
        bytes.push(b'\n');
        if bytes.len() > MAX_LAN_STATE_BYTES {
            return Err("LAN state exceeds state byte limit".into());
        }
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let temp = path.with_extension(format!("tmp-{}-{nonce}", std::process::id()));
        let mut out = std::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temp)
            .map_err(|e| e.to_string())?;
        let result = (|| -> std::io::Result<()> {
            out.write_all(&bytes)?;
            out.sync_all()?;
            std::fs::rename(&temp, path)?;
            // The old append offset is no longer valid, even if directory
            // sync fails. Only replay can establish the durable state then.
            self.uncertain = true;
            std::fs::File::open(parent)?.sync_all()
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(temp);
            return Err(format!("persisting LAN state: {e}"));
        }
        *self = Self {
            end: bytes.len(),
            records: rows.len(),
            torn: 0,
            uncertain: false,
        };
        Ok(rows.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn perf18_every_interrupted_eviction_replays_as_one_complete_state() {
        let registration = |name: &str| {
            let key = NarHashKey::from_raw_nar(name.as_bytes());
            let path = StorePath::new(format!("/store/{name}"));
            Some(row(key, &path, None).unwrap())
        };
        let mut bytes = MAGIC.to_vec();
        let initial: Changes = vec![("old".into(), registration("old"))];
        serde_json::to_writer(&mut bytes, &initial).unwrap();
        bytes.push(b'\n');
        let committed = bytes.len();
        let changes: Changes = vec![("old".into(), None), ("new".into(), registration("new"))];
        serde_json::to_writer(&mut bytes, &changes).unwrap();
        bytes.push(b'\n');
        for cut in committed..=bytes.len() {
            let mut journal = Journal::default();
            let rows = journal.replay(&bytes[..cut], 1).unwrap().unwrap();
            let expected = if cut == bytes.len() { "new" } else { "old" };
            assert_eq!(rows.len(), 1);
            assert_eq!(
                rows[expected].key,
                NarHashKey::from_raw_nar(expected.as_bytes())
            );
            assert_eq!(journal.end + journal.torn, cut);
        }
    }
}
