//! The files of this computer that other devices may browse, and other devices' files for this one.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{anyhow, Result};
use futures_util::future::BoxFuture;
use serde_json::Value;
use tauri::{AppHandle, Manager};
use zima_connect_net::webdav::{Entry, Fs};
use zima_connect_net::{Cap, FilesOp};

use crate::state::AppState;

/// What this computer offers: the usual personal folders, nothing else.
pub fn share_roots(app: &AppHandle) -> Vec<(String, PathBuf)> {
    let p = app.path();
    [("Desktop", p.desktop_dir()), ("Documents", p.document_dir()), ("Downloads", p.download_dir()), ("Pictures", p.picture_dir()), ("Music", p.audio_dir()), ("Videos", p.video_dir())]
        .into_iter()
        .filter_map(|(n, d)| d.ok().map(|d| (n.to_string(), d)))
        .filter(|(_, d)| d.is_dir())
        .collect()
}

fn entries(v: &Value) -> Vec<Entry> {
    v["entries"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|e| Entry {
                    name: e["name"].as_str().unwrap_or("").into(),
                    dir: e["dir"].as_bool().unwrap_or(false),
                    size: e["size"].as_u64().unwrap_or(0),
                    mtime: e["mtime"].as_u64().unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The other devices as folders for the local WebDAV server.
pub struct DavFs(pub Arc<AppState>);

impl DavFs {
    /// Devices that let this one browse, by the name shown in the file browser.
    fn devices(state: &AppState) -> Vec<(String, String)> {
        let mut seen: Vec<(String, String)> = Vec::new();
        for c in state.node.contacts() {
            if !c.caps.contains(&Cap::Storage) {
                continue;
            }
            let mut name: String = c.name.chars().map(|ch| if "\\/:*?\"<>|".contains(ch) { '_' } else { ch }).collect();
            if seen.iter().any(|(n, _)| *n == name) {
                name = format!("{name} ({})", c.id.chars().take(4).collect::<String>());
            }
            seen.push((name, c.id));
        }
        seen
    }

    fn id_of(state: &AppState, name: &str) -> Result<String> {
        Self::devices(state).into_iter().find(|(n, _)| n == name).map(|(_, id)| id).ok_or_else(|| anyhow!("device not found"))
    }
}

impl Fs for DavFs {
    fn devices(&self) -> BoxFuture<'static, Vec<String>> {
        let s = self.0.clone();
        Box::pin(async move { DavFs::devices(&s).into_iter().map(|(n, _)| n).collect() })
    }

    fn list(&self, device: String, path: String) -> BoxFuture<'static, Result<Vec<Entry>>> {
        let s = self.0.clone();
        Box::pin(async move {
            let id = DavFs::id_of(&s, &device)?;
            Ok(entries(&s.node.files(&id, FilesOp::List { path }).await?))
        })
    }

    fn stat(&self, device: String, path: String) -> BoxFuture<'static, Result<Entry>> {
        let s = self.0.clone();
        Box::pin(async move {
            let id = DavFs::id_of(&s, &device)?;
            let v = s.node.files(&id, FilesOp::Stat { path: path.clone() }).await?;
            Ok(Entry {
                name: path.rsplit('/').next().unwrap_or("").into(),
                dir: v["dir"].as_bool().unwrap_or(false),
                size: v["size"].as_u64().unwrap_or(0),
                mtime: v["mtime"].as_u64().unwrap_or(0),
            })
        })
    }

    fn read(&self, device: String, path: String, offset: u64, len: u64) -> BoxFuture<'static, Result<Vec<u8>>> {
        let s = self.0.clone();
        Box::pin(async move {
            let id = DavFs::id_of(&s, &device)?;
            s.node.read_file(&id, &path, offset, len).await
        })
    }
}
