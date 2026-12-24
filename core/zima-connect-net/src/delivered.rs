//! Which items from the server's queue this device already took over. The server could offer one
//! again: by mistake, after a restore from a backup, or on purpose.

use std::collections::VecDeque;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use crate::safefile;

/// The server keeps items for two days, so this is plenty.
const MOST: usize = 2000;

pub(crate) struct Delivered {
    path: PathBuf,
    seen: VecDeque<String>,
}

/// An item is recognised by its sealed content, which its sender signed. The server chooses the
/// id, and could choose another one.
fn mark(meta: &[u8]) -> String {
    let h = Sha256::digest(meta);
    h[..16].iter().map(|b| format!("{b:02x}")).collect()
}

impl Delivered {
    pub fn load(path: PathBuf) -> Self {
        let seen = safefile::load_json(&path).unwrap_or_else(|e| {
            // Worth no more than a line in the log: at worst something arrives twice.
            tracing::warn!("{e:#}");
            let _ = safefile::set_aside(&path);
            None
        });
        Self {
            path,
            seen: seen.unwrap_or_default(),
        }
    }

    pub fn has(&self, meta: &[u8]) -> bool {
        self.seen.contains(&mark(meta))
    }

    pub fn add(&mut self, meta: &[u8]) {
        self.seen.push_back(mark(meta));
        while self.seen.len() > MOST {
            self.seen.pop_front();
        }
        if let Err(e) = safefile::save_json(&self.path, &self.seen) {
            tracing::warn!("{e:#}");
        }
    }
}
