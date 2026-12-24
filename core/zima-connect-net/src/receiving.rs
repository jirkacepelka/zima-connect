//! Receiving a file: check that it fits, write it under a temporary name, and give it its own
//! name only when it is complete and on the disk. Whatever goes wrong, nothing half-done stays.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::fs::File;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::proto::{Code, Refused};

pub(crate) struct Receiving {
    pub file: File,
    part: PathBuf,
    dir: PathBuf,
    name: String,
}

impl Drop for Receiving {
    fn drop(&mut self) {
        // After `finish` it is gone already. (Windows lets go of open files a moment later.)
        if std::fs::remove_file(&self.part).is_err() && self.part.exists() {
            let part = self.part.clone();
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                let _ = std::fs::remove_file(part);
            });
        }
    }
}

/// Refuse a file that does not fit. When the system cannot tell, the attempt will.
fn check_room(dir: &Path, size: u64) -> Result<()> {
    match fs4::available_space(dir) {
        Ok(free) if free < size => bail!(Refused::new(Code::Full, "not enough free space")),
        _ => Ok(()),
    }
}

impl Receiving {
    pub async fn begin(dir: &Path, name: &str, size: u64) -> Result<Self> {
        check_room(dir, size)?;
        let name = clean(name);
        let mark: u32 = rand::random();
        // Long names must still fit with the ending.
        let short: String = name.chars().take(60).collect();
        let part = dir.join(format!("{short}.zc-{mark:08x}.part"));
        let file = File::create(&part)
            .await
            .with_context(|| format!("could not write to {}", dir.display()))?;
        Ok(Self {
            file,
            part,
            dir: dir.to_path_buf(),
            name,
        })
    }

    /// Take exactly `size` bytes.
    pub async fn fill<R: AsyncRead + Unpin>(&mut self, from: &mut R, size: u64) -> Result<()> {
        let n = tokio::io::copy(&mut from.take(size), &mut self.file).await?;
        if n != size {
            bail!("incomplete file");
        }
        Ok(())
    }

    /// Complete: a free name based on the wanted one.
    pub async fn finish(self) -> Result<PathBuf> {
        self.file.sync_all().await?;
        let path = free_name(&self.dir, &self.name)?;
        self.take_name(&path).inspect_err(|_| {
            let _ = std::fs::remove_file(&path); // the empty file that held the name
        })?;
        Ok(path)
    }

    /// Complete: exactly this name.
    pub async fn finish_as(self, path: &Path) -> Result<()> {
        self.file.sync_all().await?;
        self.take_name(path)
    }

    fn take_name(&self, path: &Path) -> Result<()> {
        std::fs::rename(&self.part, path)
            .with_context(|| format!("could not save {}", path.display()))
    }
}

/// A name without anything that could lead out of the folder or that Windows refuses.
fn clean(name: &str) -> String {
    Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("file")
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect()
}

/// Reserve the first free of `name`, `name (1)`, … by creating it empty, so that two files
/// finished at the same moment never get the same one.
fn free_name(dir: &Path, name: &str) -> Result<PathBuf> {
    let whole = Path::new(name);
    let stem = whole.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
    let ext = match whole.extension().and_then(|s| s.to_str()) {
        Some(e) => format!(".{e}"),
        None => String::new(),
    };
    let mut path = dir.join(name);
    for i in 1.. {
        match std::fs::File::create_new(&path) {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            // A folder with that name is "access denied" on Windows.
            Err(_) if path.exists() => {}
            Err(e) => return Err(e).with_context(|| format!("could not save {}", path.display())),
        }
        path = dir.join(format!("{stem} ({i}){ext}"));
    }
    Ok(path)
}

/// Remove what a crash left behind. Young ones may belong to another copy of the app.
pub(crate) fn tidy(dir: &Path) {
    let ours = |n: &str| {
        let mark = n.strip_suffix(".part").and_then(|n| n.rsplit_once(".zc-"));
        mark.is_some_and(|(_, m)| m.len() == 8 && m.bytes().all(|b| b.is_ascii_hexdigit()))
    };
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let old = e.metadata().and_then(|m| m.modified()).is_ok_and(|t| {
            t.elapsed()
                .is_ok_and(|d| d > Duration::from_secs(24 * 3600))
        });
        if old && e.file_name().to_str().is_some_and(ours) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Remove contents (`.bin`) whose description (`.json`) was lost, once they are older than
/// anything that is kept. Nobody could ask for them, they only take up room.
pub(crate) fn drop_orphans(dir: &Path, kept_for: Duration) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        let age = e.metadata().and_then(|m| m.modified()).map(|t| t.elapsed());
        if p.extension().is_some_and(|x| x == "bin")
            && !p.with_extension("json").exists()
            && matches!(age, Ok(Ok(a)) if a > kept_for)
        {
            let _ = std::fs::remove_file(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contents_without_a_description_go_away() {
        let d = std::env::temp_dir().join(format!("zc-orphans-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let old = std::time::SystemTime::now() - Duration::from_secs(1000);
        for (n, when) in [
            ("a.bin", old),
            ("b.bin", old),
            ("c.bin", old + Duration::from_secs(990)),
        ] {
            let f = std::fs::File::create(d.join(n)).unwrap();
            f.set_modified(when).unwrap();
        }
        std::fs::write(d.join("b.json"), "").unwrap();
        drop_orphans(&d, Duration::from_secs(500));
        let there = |n: &str| d.join(n).exists();
        assert!(!there("a.bin") && there("b.bin") && there("c.bin"));
    }

    #[test]
    fn a_file_that_does_not_fit_is_refused_before_it_starts() {
        let d = std::env::temp_dir();
        assert!(check_room(&d, 1000).is_ok());
        let e = check_room(&d, u64::MAX).unwrap_err();
        assert_eq!(e.downcast_ref::<Refused>().unwrap().code, Code::Full);
    }

    #[test]
    fn names_stay_in_the_folder() {
        assert_eq!(clean("../../x.txt"), "x.txt");
        assert_eq!(clean(".."), "file");
        assert_eq!(clean("a*b?.txt"), "a_b_.txt");
    }
}
