use std::path::PathBuf;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::safefile;

/// A paired device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub platform: String,
}

pub struct Store {
    path: PathBuf,
    peers: Vec<Peer>,
}

impl Store {
    /// An error when the file is damaged and there is no good second copy.
    pub fn load(path: PathBuf) -> Result<Self> {
        let peers = safefile::load_json(&path)?.unwrap_or_default();
        Ok(Self { path, peers })
    }

    /// No pairings yet; the first change creates the file.
    pub fn empty(path: PathBuf) -> Self {
        let peers = Vec::new();
        Self { path, peers }
    }

    /// Only what is safely on the disk counts.
    fn replace(&mut self, peers: Vec<Peer>) -> Result<()> {
        safefile::save_json(&self.path, &peers)?;
        self.peers = peers;
        Ok(())
    }

    pub fn peers(&self) -> Vec<Peer> {
        self.peers.clone()
    }
    pub fn contains(&self, id: &str) -> bool {
        self.peers.iter().any(|p| p.id == id)
    }
    pub fn get(&self, id: &str) -> Option<Peer> {
        self.peers.iter().find(|p| p.id == id).cloned()
    }
    pub fn add(&mut self, peer: Peer) -> Result<()> {
        let mut peers = self.peers.clone();
        peers.retain(|p| p.id != peer.id);
        peers.push(peer);
        self.replace(peers)
    }
    pub fn remove(&mut self, id: &str) -> Result<()> {
        let mut peers = self.peers.clone();
        peers.retain(|p| p.id != id);
        self.replace(peers)
    }
}
