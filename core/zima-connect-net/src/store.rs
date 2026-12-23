use std::path::PathBuf;

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

use crate::household::Cap;
use crate::safefile;

/// A paired device.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Peer {
    pub id: String,
    pub name: String,
    pub platform: String,
    /// What this peer may do here. `None`: paired before permissions existed, everything is
    /// allowed until the user decides.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caps: Option<Vec<Cap>>,
}

impl Peer {
    pub fn may(&self, cap: Cap) -> bool {
        self.caps.as_ref().is_none_or(|c| c.contains(&cap))
    }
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
    /// A new pairing gets the careful default; pairing again keeps what the user chose.
    pub fn add(&mut self, mut peer: Peer) -> Result<()> {
        let chosen = self.get(&peer.id).and_then(|p| p.caps);
        peer.caps = Some(chosen.unwrap_or_else(|| Cap::DIRECT_DEFAULT.to_vec()));
        let mut peers = self.peers.clone();
        peers.retain(|p| p.id != peer.id);
        peers.push(peer);
        self.replace(peers)
    }
    pub fn set_caps(&mut self, id: &str, caps: Vec<Cap>) -> Result<()> {
        let mut peers = self.peers.clone();
        let Some(p) = peers.iter_mut().find(|p| p.id == id) else {
            bail!("unknown device")
        };
        p.caps = Some(caps);
        self.replace(peers)
    }
    pub fn remove(&mut self, id: &str) -> Result<()> {
        let mut peers = self.peers.clone();
        peers.retain(|p| p.id != id);
        self.replace(peers)
    }
}
