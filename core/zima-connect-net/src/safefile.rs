//! Small files that must survive a power cut, a full disk and a damaged disk block.
//!
//! * [`write`] never leaves a half-written file: the content goes to a file next to the target,
//!   is flushed to the disk and then takes the target's name in one step.
//! * [`save_json`] additionally keeps a second copy (`name.bak`) with the same content.
//! * [`load_json`] tells "there is no file" from "the file is damaged". A damaged file is put
//!   aside (`name.damaged-<time>`) and the second copy is used; without one the caller gets an
//!   error and decides. Data is never silently replaced by an empty default.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Context, Result};
use serde::{de::DeserializeOwned, Serialize};

static LOCK: Mutex<()> = Mutex::new(());

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = OsString::from(path);
    s.push(suffix);
    PathBuf::from(s)
}

/// Replace `path` with `bytes` in one step, or leave it exactly as it was.
pub fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    replace(path, bytes, path, false).with_context(|| format!("could not save {}", path.display()))
}

/// Like [`write`], for secrets: on Unix only this user can read the file, from the first moment.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    replace(path, bytes, path, true).with_context(|| format!("could not save {}", path.display()))
}

/// `like`: an existing file whose permissions the new one takes over.
fn replace(path: &Path, bytes: &[u8], like: &Path, private: bool) -> std::io::Result<()> {
    let tmp = with_suffix(path, ".tmp");
    let r = fill(&tmp, bytes, like, private).and_then(|()| rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
        return r;
    }
    // Make the new name itself durable.
    #[cfg(unix)]
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        if let Ok(d) = std::fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

fn fill(tmp: &Path, bytes: &[u8], like: &Path, private: bool) -> std::io::Result<()> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let old = std::fs::metadata(like).ok().map(|m| m.permissions().mode());
        let mode = if private { Some(0o600) } else { old };
        if let Some(m) = mode {
            // A file left over from a crash would keep its own permissions.
            let _ = std::fs::remove_file(tmp);
            o.mode(m & 0o777);
        }
        let mut f = o.open(tmp)?;
        if let Some(m) = mode {
            let _ = f.set_permissions(std::fs::Permissions::from_mode(m & 0o777));
        }
        f.write_all(bytes)?;
        f.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = (like, private);
        let mut f = o.open(tmp)?;
        f.write_all(bytes)?;
        f.sync_all()
    }
}

/// On Windows a virus scanner may hold the old file for a moment: try again shortly.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e)
                if cfg!(windows)
                    && tries < 5
                    && e.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                tries += 1;
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            r => return r,
        }
    }
}

/// Save `value` as JSON, plus a second copy next to it.
pub fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write(path, &bytes)?;
    // The main file is already safe; a missing copy is no reason to fail.
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    if let Err(e) = replace(&with_suffix(path, ".bak"), &bytes, path, false) {
        tracing::warn!("no second copy of {}: {e}", path.display());
    }
    Ok(())
}

/// Load what [`save_json`] wrote. `None` when there is nothing yet.
pub fn load_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    load_checked(path, |b| Ok(serde_json::from_slice(b)?))
}

/// Same with an own check of the content (e.g. a signature).
pub fn load_checked<T>(path: &Path, parse: impl Fn(&[u8]) -> Result<T>) -> Result<Option<T>> {
    let why = match read(path)? {
        Some(b) => match parse(&b) {
            Ok(v) => return Ok(Some(v)),
            Err(e) => Some(e),
        },
        None => None,
    };
    let copy = read(&with_suffix(path, ".bak"))?.and_then(|b| parse(&b).ok().map(|v| (b, v)));
    match (why, copy) {
        (why, Some((bytes, v))) => {
            if let Some(e) = why {
                let kept = set_aside(path)?;
                tracing::error!(
                    "{} is damaged ({e}); using its second copy, the damaged one is {}",
                    path.display(),
                    kept.display()
                );
            }
            // Still usable when the disk refuses: the copy stays where it is.
            if let Err(e) = write(path, &bytes) {
                tracing::error!("{e:#}");
            }
            Ok(Some(v))
        }
        (Some(e), None) => Err(anyhow!("{} is damaged: {e}", path.display())),
        (None, None) => Ok(None),
    }
}

/// One of many small files that are written once and never changed (queue, shelf), so there is no
/// second copy. A damaged one is put aside and skipped.
pub fn load_item<T: DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = read(path).inspect_err(|e| tracing::warn!("{e:#}")).ok()??;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::error!("{} is damaged: {e}", path.display());
            let _ = set_aside(path).inspect_err(|e| tracing::warn!("{e:#}"));
            None
        }
    }
}

/// `None` = no such file. Any other problem (permissions, disk) is an error, not "empty".
pub(crate) fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow!("could not read {}: {e}", path.display())),
    }
}

/// Move a damaged file out of the way, never over an older one. Returns its new place.
pub fn set_aside(path: &Path) -> Result<PathBuf> {
    let t = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let to = with_suffix(path, &format!(".damaged-{t}"));
    rename(path, &to).with_context(|| format!("could not put {} aside", path.display()))?;
    Ok(to)
}

/// Remove the file and its second copy (the copy first, so the file cannot come back).
pub fn remove(path: &Path) -> Result<()> {
    for p in [with_suffix(path, ".bak"), path.to_path_buf()] {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("could not remove {}", p.display()))
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zc-safefile-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn aside(d: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(d)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.to_string_lossy().contains(".damaged-"))
            .collect()
    }

    #[test]
    fn a_missing_file_is_not_an_error() {
        let d = dir("missing");
        assert_eq!(load_json::<Vec<u32>>(&d.join("x.json")).unwrap(), None);
    }

    #[test]
    fn a_failed_write_keeps_the_old_content() {
        let d = dir("failed");
        let p = d.join("x.json");
        save_json(&p, &vec![1u32]).unwrap();
        // The place for the new content cannot be written (like on a full disk).
        std::fs::create_dir(with_suffix(&p, ".tmp")).unwrap();
        assert!(save_json(&p, &vec![2u32]).is_err());
        assert_eq!(load_json::<Vec<u32>>(&p).unwrap(), Some(vec![1]));
    }

    #[test]
    fn a_damaged_or_cut_file_comes_back_from_the_second_copy() {
        for (i, bad) in [&b"{ not json"[..], b"", b"[1,"].into_iter().enumerate() {
            let d = dir(&format!("damaged{i}"));
            let p = d.join("x.json");
            save_json(&p, &vec![1u32, 2]).unwrap();
            std::fs::write(&p, bad).unwrap();
            assert_eq!(load_json::<Vec<u32>>(&p).unwrap(), Some(vec![1, 2]));
            // The damaged content is kept aside and the main file is good again.
            let kept = aside(&d);
            assert_eq!(kept.len(), 1);
            assert_eq!(std::fs::read(&kept[0]).unwrap(), bad);
            assert_eq!(std::fs::read(&p).unwrap(), b"[\n  1,\n  2\n]");
        }
    }

    #[test]
    fn a_lost_file_comes_back_from_the_second_copy() {
        let d = dir("lost");
        let p = d.join("x.json");
        save_json(&p, &vec![5u32]).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(load_json::<Vec<u32>>(&p).unwrap(), Some(vec![5]));
    }

    #[test]
    fn without_a_good_copy_it_is_an_error_every_time() {
        let d = dir("nocopy");
        let p = d.join("x.json");
        std::fs::write(&p, "{ cut").unwrap(); // written by an older version: no second copy
        for _ in 0..2 {
            let e = load_json::<Vec<u32>>(&p).unwrap_err().to_string();
            assert!(e.contains("x.json") && e.contains("damaged"), "{e}");
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"{ cut");
    }

    #[test]
    fn a_removed_file_does_not_come_back() {
        let d = dir("removed");
        let p = d.join("x.json");
        save_json(&p, &vec![5u32]).unwrap();
        remove(&p).unwrap();
        assert_eq!(load_json::<Vec<u32>>(&p).unwrap(), None);
        remove(&p).unwrap(); // nothing to remove is fine
    }

    #[cfg(unix)]
    #[test]
    fn a_rewrite_keeps_the_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("mode");
        let p = d.join("x.json");
        save_json(&p, &1u32).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        save_json(&p, &2u32).unwrap();
        for f in [p.clone(), with_suffix(&p, ".bak")] {
            let mode = std::fs::metadata(f).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
    }
}
