//! The administrator's password: first set-up, check, and brakes against guessing.

use std::collections::HashMap;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use zima_connect_net::safefile;

/// Wrong attempts from one address before it has to wait: 2, 4, 8 … seconds, at most 15 minutes.
const FREE: u32 = 5;
const LONGEST: Duration = Duration::from_secs(15 * 60);
/// Wrong attempts from all addresses together in an hour.
const ALL_PER_HOUR: u32 = 100;
const HOUR: Duration = Duration::from_secs(3600);

#[derive(Serialize, Deserialize, Clone)]
struct Record {
    /// Up to 0.5.5: salt of the old hash. Now empty; it stays in the file so that an older server
    /// does not take the file for damaged and let anybody choose a new password.
    #[serde(default)]
    salt: String,
    /// `$argon2id$…`, or the hexadecimal hash of versions up to 0.5.5.
    hash: String,
}

enum Saved {
    None,
    Some(Record),
    /// The file is there but cannot be used. Never the same as "no password yet".
    Damaged(String),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Denied {
    Wrong,
    /// Too many attempts: wait this many seconds.
    Wait(u64),
    /// Already set up, not set up yet, damaged, too short…
    Other(String),
}

#[derive(Default)]
struct Attempts {
    by: HashMap<IpAddr, (u32, Instant)>,
    all: Option<(u32, Instant)>,
}

impl Attempts {
    /// Count an attempt as wrong before it is checked, so attempts at the same moment do not slip
    /// through; [`Attempts::right`] takes it back.
    fn start(&mut self, from: IpAddr, now: Instant) -> Result<(), u64> {
        let left = |since: Instant, pause: Duration| {
            (since + pause)
                .checked_duration_since(now)
                .filter(|d| !d.is_zero())
                .map(|d| d.as_secs() + 1)
        };
        self.by
            .retain(|_, (_, at)| now.saturating_duration_since(*at) < HOUR);
        if let Some((n, at)) = self.by.get(&from).filter(|(n, _)| *n >= FREE) {
            let pause = Duration::from_secs(2u64 << (n - FREE).min(10)).min(LONGEST);
            if let Some(s) = left(*at, pause) {
                return Err(s);
            }
        }
        let (n, since) = match self.all {
            Some((n, since)) if left(since, HOUR).is_some() => (n, since),
            _ => (0, now),
        };
        if n >= ALL_PER_HOUR {
            return Err(left(since, HOUR).unwrap_or(1));
        }
        self.all = Some((n + 1, since));
        let e = self.by.entry(from).or_insert((0, now));
        *e = (e.0 + 1, now);
        Ok(())
    }

    fn right(&mut self, from: IpAddr) {
        self.by.remove(&from);
        if let Some((n, _)) = &mut self.all {
            *n = n.saturating_sub(1);
        }
    }
}

pub struct Admin {
    path: PathBuf,
    saved: Mutex<Saved>,
    /// Needed for the first password. New at every start, shown only in the server's log.
    code: String,
    attempts: Mutex<Attempts>,
    /// One check at a time: each takes 19 MB and some processor time.
    checking: tokio::sync::Mutex<()>,
}

/// Who is signed in: until 30 days pass (as the cookie), the password changes or the server restarts.
#[derive(Default)]
pub struct Sessions(HashMap<String, Instant>);

impl Sessions {
    pub const DAYS: u64 = 30;

    pub fn add(&mut self, token: String, now: Instant) {
        self.0.retain(|_, at| Self::fresh(*at, now));
        self.0.insert(token, now);
    }

    pub fn valid(&self, token: &str, now: Instant) -> bool {
        self.0.get(token).is_some_and(|at| Self::fresh(*at, now))
    }

    pub fn remove(&mut self, token: &str) {
        self.0.remove(token);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    fn fresh(at: Instant, now: Instant) -> bool {
        now.saturating_duration_since(at) < Duration::from_secs(Self::DAYS * 24 * 3600)
    }
}

/// 8 letters and digits that cannot be mistaken for one another.
fn new_code() -> String {
    const SIGNS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let pick = |_| SIGNS[rand::Rng::gen_range(&mut rand::thread_rng(), 0..SIGNS.len())] as char;
    let c: String = (0..8).map(pick).collect();
    format!("{}-{}", &c[..4], &c[4..])
}

/// How versions up to 0.5.5 hashed.
fn old_hash(salt: &str, password: &str) -> String {
    let mut h = Sha256::digest(format!("{salt}{password}").as_bytes());
    for _ in 0..50_000 {
        let mut d = Sha256::new();
        d.update(h);
        d.update(salt.as_bytes());
        d.update(password.as_bytes());
        h = d.finalize();
    }
    h.iter().map(|x| format!("{x:02x}")).collect()
}

fn hash(password: &str) -> Result<String, String> {
    Argon2::default() // Argon2id, 19 MB
        .hash_password(password.as_bytes(), &SaltString::generate(&mut OsRng))
        .map(|h| h.to_string())
        .map_err(|e| e.to_string())
}

fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |x, (a, b)| x | (a ^ b)) == 0
}

fn matches(r: &Record, password: &str) -> bool {
    match PasswordHash::new(&r.hash) {
        Ok(h) => Argon2::default()
            .verify_password(password.as_bytes(), &h)
            .is_ok(),
        Err(_) => same(&old_hash(&r.salt, password), &r.hash),
    }
}

fn load(path: &Path) -> Saved {
    let bad = |e: String| {
        Saved::Damaged(format!(
            "the file with the administrator password ({}) cannot be used: {e}. Restore it from \
             a backup, or delete it and restart the server to choose a new password",
            path.display()
        ))
    };
    match std::fs::read(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::None,
        Err(e) => bad(e.to_string()),
        Ok(b) => match serde_json::from_slice(&b) {
            Ok(r) => Saved::Some(r),
            Err(e) => bad(e.to_string()),
        },
    }
}

impl Admin {
    pub fn load(path: PathBuf) -> Self {
        Self {
            saved: Mutex::new(load(&path)),
            path,
            code: new_code(),
            attempts: Mutex::default(),
            checking: tokio::sync::Mutex::new(()),
        }
    }

    /// A password is set, or was and cannot be read.
    pub fn configured(&self) -> bool {
        !matches!(*self.saved.lock().unwrap(), Saved::None)
    }

    /// What to print when the server starts.
    pub fn notice(&self) -> Option<String> {
        match &*self.saved.lock().unwrap() {
            Saved::None => Some(format!(
                "No administrator password yet. Open the dashboard and enter this code: {}",
                self.code
            )),
            Saved::Damaged(m) => Some(format!("Warning: {m}")),
            Saved::Some(_) => None,
        }
    }

    fn record(&self) -> Result<Record, Denied> {
        match &*self.saved.lock().unwrap() {
            Saved::Some(r) => Ok(r.clone()),
            Saved::None => Err(Denied::Other("no administrator password set yet".into())),
            Saved::Damaged(m) => Err(Denied::Other(m.clone())),
        }
    }

    fn save(&self, hash: String) -> Result<(), Denied> {
        let r = Record {
            salt: String::new(),
            hash,
        };
        let bytes = serde_json::to_vec(&r).unwrap_or_default();
        safefile::write_private(&self.path, &bytes).map_err(|e| Denied::Other(format!("{e:#}")))?;
        *self.saved.lock().unwrap() = Saved::Some(r);
        Ok(())
    }

    fn start(&self, from: IpAddr) -> Result<(), Denied> {
        let mut a = self.attempts.lock().unwrap();
        a.start(from, Instant::now()).map_err(Denied::Wait)
    }

    async fn hashed(password: String) -> Result<String, Denied> {
        if password.chars().count() < 8 {
            return Err(Denied::Other("use at least 8 characters".into()));
        }
        tokio::task::spawn_blocking(move || hash(&password))
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
            .map_err(Denied::Other)
    }

    /// Choose the first password. Only somebody who can read the server's log knows the code.
    pub async fn set_up(&self, from: IpAddr, code: &str, password: String) -> Result<(), Denied> {
        let _one = self.checking.lock().await;
        if self.configured() {
            return Err(Denied::Other(
                "an administrator password is already set".into(),
            ));
        }
        self.start(from)?;
        let plain = |s: &str| -> String {
            let s = s.chars().filter(|c| c.is_alphanumeric());
            s.collect::<String>().to_uppercase()
        };
        if !same(&plain(code), &plain(&self.code)) {
            return Err(Denied::Wrong);
        }
        self.attempts.lock().unwrap().right(from);
        self.save(Self::hashed(password).await?)
    }

    /// Check the password; an old hash is replaced by a new one.
    pub async fn check(&self, from: IpAddr, password: String) -> Result<(), Denied> {
        let _one = self.checking.lock().await;
        let r = self.record()?;
        self.start(from)?;
        let old = !r.hash.starts_with("$argon2");
        let p = password.clone();
        let ok = tokio::task::spawn_blocking(move || matches(&r, &p)).await;
        if !ok.unwrap_or(false) {
            return Err(Denied::Wrong);
        }
        self.attempts.lock().unwrap().right(from);
        if old {
            // Not a reason to refuse the right password: the next sign-in tries again.
            let new = tokio::task::spawn_blocking(move || hash(&password)).await;
            if let Err(e) = new
                .unwrap_or_else(|e| Err(e.to_string()))
                .map_err(Denied::Other)
                .and_then(|h| self.save(h))
            {
                println!("Warning: the password could not be stored in the new way: {e:?}");
            }
        }
        Ok(())
    }

    pub async fn change(&self, from: IpAddr, old: String, new: String) -> Result<(), Denied> {
        self.check(from, old).await?;
        let hash = Self::hashed(new).await?;
        self.save(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1));
    const YOU: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));

    fn file(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zc-admin-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d.join("admin.json")
    }

    fn pw() -> String {
        "correct horse".into()
    }

    #[tokio::test]
    async fn the_first_password_needs_the_code_from_the_log() {
        let p = file("first");
        let a = Admin::load(p.clone());
        assert!(a.notice().unwrap().contains(&a.code));
        for bad in ["", "ABCD-EFGH", "1"] {
            assert_eq!(a.set_up(ME, bad, pw()).await, Err(Denied::Wrong));
        }
        assert!(!a.configured() && !p.exists());
        // Case, spaces and the dash do not matter.
        let code = format!(" {} ", a.code.to_lowercase().replace('-', " "));
        a.set_up(ME, &code, pw()).await.unwrap();
        a.check(ME, pw()).await.unwrap();
        // It works once, and after a restart there is no code at all.
        let code = a.code.clone();
        assert!(a.set_up(ME, &code, pw()).await.is_err());
        let a = Admin::load(p.clone());
        assert!(a.notice().is_none());
        a.check(ME, pw()).await.unwrap();
        assert!(std::fs::read_to_string(&p).unwrap().contains("$argon2id$"));
    }

    #[tokio::test]
    async fn an_old_password_works_and_is_stored_in_the_new_way() {
        let p = file("old");
        let hash = old_hash("abcd", &pw());
        std::fs::write(&p, format!("{{\"salt\":\"abcd\",\"hash\":\"{hash}\"}}")).unwrap();
        let a = Admin::load(p.clone());
        assert_eq!(a.check(ME, "wrong one".into()).await, Err(Denied::Wrong));
        assert!(!std::fs::read_to_string(&p).unwrap().contains("argon2"));
        a.check(ME, pw()).await.unwrap();
        let now = std::fs::read_to_string(&p).unwrap();
        assert!(now.contains("$argon2id$") && !now.contains(&hash));
        let a = Admin::load(p);
        a.check(ME, pw()).await.unwrap();
        assert_eq!(a.check(ME, "wrong one".into()).await, Err(Denied::Wrong));
        // A server of version 0.5.5 can still read the file: locked, not open to everybody.
        assert!(now.contains("\"salt\":\"\""));
    }

    #[tokio::test]
    async fn a_damaged_file_does_not_open_the_server() {
        let p = file("damaged");
        std::fs::write(&p, "{\"salt\":").unwrap();
        let a = Admin::load(p.clone());
        assert!(a.configured());
        assert!(a.notice().unwrap().contains("admin.json"));
        let code = a.code.clone();
        assert!(a.set_up(ME, &code, pw()).await.is_err());
        assert!(a.check(ME, pw()).await.is_err());
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "{\"salt\":");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn many_attempts_at_once_do_not_help() {
        let p = file("guess");
        let a = std::sync::Arc::new(Admin::load(p));
        let code = a.code.clone();
        a.set_up(ME, &code, pw()).await.unwrap();
        let tries = (0..40).map(|i| {
            let a = a.clone();
            tokio::spawn(async move { a.check(YOU, format!("guess {i}")).await })
        });
        let r = futures_util::future::join_all(tries).await;
        let wrong = r.iter().filter(|r| matches!(r, Ok(Err(Denied::Wrong))));
        assert_eq!(wrong.count(), FREE as usize);
        // Even the right password has to wait there, elsewhere it does not.
        assert!(matches!(a.check(YOU, pw()).await, Err(Denied::Wait(_))));
        a.check(ME, pw()).await.unwrap();
    }

    #[test]
    fn a_sign_in_ends() {
        let mut s = Sessions::default();
        let t = Instant::now();
        let day = |n: u64| t + Duration::from_secs(n * 24 * 3600);
        s.add("a".into(), t);
        assert!(s.valid("a", day(29)) && !s.valid("b", t));
        assert!(!s.valid("a", day(30)));
        s.add("b".into(), day(40));
        assert_eq!(s.0.len(), 1, "old ones are forgotten");
        s.clear();
        assert!(!s.valid("b", day(40)));
    }

    #[test]
    fn the_wait_grows_and_ends() {
        let mut a = Attempts::default();
        let t = Instant::now();
        let at = |s| t + Duration::from_secs(s);
        for _ in 0..FREE {
            a.start(ME, t).unwrap();
        }
        assert!(a.start(ME, at(1)).is_err());
        a.start(ME, at(2)).unwrap();
        assert!(a.start(ME, at(5)).is_err());
        a.start(ME, at(6)).unwrap();
        a.right(ME);
        a.start(ME, at(6)).unwrap();
        // From many addresses.
        let mut a = Attempts::default();
        let ip = |i: u32| IpAddr::V4(std::net::Ipv4Addr::from_bits(i));
        for i in 0..ALL_PER_HOUR {
            a.start(ip(i), t).unwrap();
        }
        assert!(a.start(ip(5000), at(60)).is_err());
        a.start(ip(5000), at(3600)).unwrap();
    }
}
