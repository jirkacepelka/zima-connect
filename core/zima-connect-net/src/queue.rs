//! Things kept on the server: the queue for devices that are off, and the shelf.

use super::*;

impl Node {
    /// Queue only for household devices, when the failure was "unreachable".
    pub(crate) fn should_queue(&self, peer_id: &str, e: &anyhow::Error) -> bool {
        e.downcast_ref::<Unreachable>().is_some()
            && self
                .inner
                .membership
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|m| m.snapshot.device(peer_id).is_some())
    }

    /// Seal `payload` for the recipient, sign it, and leave it on the server.
    pub(crate) async fn deposit(
        &self,
        peer_id: &str,
        kind: Kind,
        payload: Payload,
        body: Option<Body>,
    ) -> Result<Delivery> {
        let hub = {
            let g = self.inner.membership.lock().unwrap();
            g.as_ref().ok_or_else(|| anyhow!("not joined"))?.hub.clone()
        };
        let rcpt: EndpointId = peer_id.parse().map_err(|e| anyhow!("bad peer id: {e}"))?;
        let meta = seal::seal_bytes(&rcpt, &serde_json::to_vec(&payload)?)?;
        let sig = self.inner.endpoint.secret_key().sign(&meta);
        let size = match &body {
            Some(Body::Sealed { size, .. }) => seal::sealed_size(*size),
            _ => 0,
        };
        let item = Item {
            kind,
            meta: base64::engine::general_purpose::STANDARD.encode(&meta),
            sig,
            size,
        };
        let req = Request::Deposit {
            to: peer_id.to_string(),
            item,
        };
        match self.request(hub, req, body).await {
            Ok(Response::Queued) => Ok(Delivery::Queued),
            Ok(_) => bail!("unexpected response"),
            Err(e) if e.downcast_ref::<Unreachable>().is_some() => {
                bail!("device and server are both unreachable")
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn hub_addr(&self) -> Result<EndpointAddr> {
        let g = self.inner.membership.lock().unwrap();
        Ok(g.as_ref().ok_or_else(|| anyhow!("not joined"))?.hub.clone())
    }

    /// Put a file on your personal shelf on the server (reachable from all your devices).
    pub async fn shelf_put(&self, path: &Path) -> Result<ShelfItem> {
        let meta = tokio::fs::metadata(path).await.context("reading file")?;
        let size = meta.len();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("bad file name"))?
            .to_string();
        let file = tokio::fs::File::open(path).await?;
        let req = Request::ShelfPut {
            name,
            size,
            audience: shelf::Audience::default(),
        };
        match self
            .request(self.hub_addr()?, req, Some(Body::Plain(file, size)))
            .await?
        {
            Response::ShelfItem { item } => Ok(item),
            _ => bail!("unexpected response"),
        }
    }

    /// What is on the shelf for this person.
    pub async fn shelf_list(&self) -> Result<Vec<ShelfItem>> {
        match self
            .request(self.hub_addr()?, Request::ShelfList, None)
            .await?
        {
            Response::Shelf { items } => Ok(items),
            _ => bail!("unexpected response"),
        }
    }

    /// Download a shelf item into the download folder. Returns the saved path.
    pub async fn shelf_get(&self, id: &str) -> Result<PathBuf> {
        self.shelf_get_in(id, &self.inner.cfg.download_dir).await
    }

    /// Download a shelf item into `dir` (e.g. a preview cache). Returns the saved path.
    pub async fn shelf_get_in(&self, id: &str, dir: &Path) -> Result<PathBuf> {
        tokio::fs::create_dir_all(dir).await?;
        let req = Request::ShelfGet { id: id.to_string() };
        let (answer, mut recv, _busy) = self.call(self.hub_addr()?, req, None).await?;
        let Response::ShelfItem { item } = answer else {
            bail!("unexpected response")
        };
        let mut file = Receiving::begin(dir, &item.name, item.size).await?;
        file.fill(&mut recv, item.size)
            .await
            .context("download was interrupted")?;
        file.finish().await
    }

    /// Take a file off the shelf (the person who put it there, or the owner).
    pub async fn shelf_delete(&self, id: &str) -> Result<()> {
        match self
            .request(
                self.hub_addr()?,
                Request::ShelfDelete { id: id.to_string() },
                None,
            )
            .await?
        {
            Response::Ok => Ok(()),
            _ => bail!("unexpected response"),
        }
    }

    /// Collect everything the server kept for this device while it was offline.
    pub async fn pull_inbox(&self) -> Result<usize> {
        self.pull(false).await
    }

    /// `patient`: leave out items that failed a moment ago (see [`Backoff`]).
    pub(crate) async fn pull(&self, patient: bool) -> Result<usize> {
        let _one = self.inner.pulling.lock().await;
        let hub = {
            let g = self.inner.membership.lock().unwrap();
            match g.as_ref() {
                Some(m) => m.hub.clone(),
                None => return Ok(0),
            }
        };
        let entries = match self.request(hub.clone(), Request::Inbox, None).await? {
            Response::Inbox { entries } => entries,
            _ => bail!("unexpected response"),
        };
        self.inner
            .backoff
            .lock()
            .unwrap()
            .0
            .retain(|id, _| entries.iter().any(|e| &e.id == id));
        let mut n = 0;
        for e in entries {
            if patient && !self.inner.backoff.lock().unwrap().due(&e.id) {
                continue;
            }
            if self.was_delivered(&e) {
                self.take_off(&hub, &e.id).await;
                continue;
            }
            match self.fetch_entry(&hub, &e).await {
                Ok(()) => n += 1,
                Err(err) => {
                    tracing::warn!("inbox item {} failed: {err:#}", e.id);
                    self.inner.backoff.lock().unwrap().failed(&e.id);
                }
            }
        }
        Ok(n)
    }

    async fn fetch_entry(&self, hub: &EndpointAddr, e: &mailbox::Entry) -> Result<()> {
        let req = Request::Fetch { id: e.id.clone() };
        let (answer, mut recv, busy) = self.call(hub.clone(), req, None).await?;
        let Response::Entry { entry } = answer else {
            bail!("unexpected response")
        };
        if self.was_delivered(&entry) {
            bail!("the server sent something else than it listed");
        }
        let result = self.open_entry(&entry, &mut recv).await;
        drop(busy);
        // The server deletes its only copy on Ack: only after delivery, or when it can never work.
        let done = match &result {
            Ok(()) => true,
            Err(e) => e.downcast_ref::<Unusable>().is_some(),
        };
        if done {
            self.take_off(hub, &entry.id).await;
        }
        result
    }

    /// Tell the server to delete an item.
    async fn take_off(&self, hub: &EndpointAddr, id: &str) {
        let req = Request::Ack { id: id.into() };
        if let Err(e) = self.request(hub.clone(), req, None).await {
            tracing::debug!("could not confirm {id}: {e:#}");
        }
    }

    fn was_delivered(&self, e: &mailbox::Entry) -> bool {
        let meta = base64::engine::general_purpose::STANDARD.decode(&e.item.meta);
        meta.is_ok_and(|m| self.inner.delivered.lock().unwrap().has(&m))
    }

    /// Verify, authorise and decrypt one queued item, then emit it as a normal event.
    async fn open_entry<R: tokio::io::AsyncRead + Unpin>(
        &self,
        entry: &mailbox::Entry,
        recv: &mut R,
    ) -> Result<()> {
        let from: EndpointId = entry.from.parse().map_err(|_| unusable("bad sender id"))?;
        let meta = base64::engine::general_purpose::STANDARD
            .decode(&entry.item.meta)
            .map_err(|_| unusable("corrupted item"))?;
        from.verify(&meta, &entry.item.sig)
            .map_err(|_| unusable("item is not signed by its sender"))?;
        let cap = match entry.item.kind {
            Kind::Clipboard => Cap::Clipboard,
            Kind::Notify => Cap::Notifications,
            Kind::File => Cap::Files,
        };
        // Same rules as for live delivery, checked on this device.
        let who = match self.authorize(&entry.from, Some(cap)).await {
            Ok(w) => w,
            // Final only when our copy of the rules is certainly the current one.
            Err(m) if matches!(self.sync().await, Ok(false)) => return Err(unusable(m)),
            Err(m) => bail!(m),
        };
        let payload =
            seal::open_bytes(self.inner.endpoint.secret_key(), &meta).map_err(unusable)?;
        let payload: Payload = serde_json::from_slice(&payload).map_err(unusable)?;
        let ev = &self.inner.events;
        match payload {
            Payload::Clipboard { text } if entry.item.kind == Kind::Clipboard => {
                ev.send(Event::Clipboard {
                    from: who.id,
                    from_name: who.name,
                    text,
                })
                .map_err(|_| anyhow!("the app is not listening yet"))?;
            }
            Payload::Notify { app, title, body } if entry.item.kind == Kind::Notify => {
                ev.send(Event::Notification {
                    from: who.id,
                    from_name: who.name,
                    app,
                    title,
                    body,
                })
                .map_err(|_| anyhow!("the app is not listening yet"))?;
            }
            Payload::File { name, size, body } if entry.item.kind == Kind::File => {
                let total = entry.item.size;
                if total != seal::sealed_size(size) {
                    return Err(unusable("corrupted item"));
                }
                let mut header = [0u8; seal::HEADER];
                recv.read_exact(&mut header).await?;
                if seal::header_hash(&header) != body {
                    return Err(unusable("file does not belong to this item"));
                }
                let mut opener = seal::Opener::new(self.inner.endpoint.secret_key(), &header)
                    .map_err(unusable)?;
                let mut f = Receiving::begin(&self.inner.cfg.download_dir, &name, size).await?;
                let mut consumed = seal::HEADER as u64;
                let mut written = 0u64;
                loop {
                    let mut len = [0u8; 4];
                    recv.read_exact(&mut len).await?;
                    let len = u32::from_be_bytes(len) as usize;
                    if len > seal::Opener::MAX_CT {
                        return Err(unusable("corrupted item"));
                    }
                    let mut ct = vec![0u8; len];
                    recv.read_exact(&mut ct).await?;
                    consumed += 4 + len as u64;
                    if consumed > total {
                        return Err(unusable("corrupted item"));
                    }
                    let last = consumed == total;
                    let pt = opener.open(&ct, last).map_err(unusable)?;
                    written += pt.len() as u64;
                    f.file.write_all(&pt).await?;
                    if last {
                        break;
                    }
                }
                if written != size {
                    return Err(unusable("incomplete file"));
                }
                // On the disk for certain before the server deletes its copy.
                let path = f.finish().await?;
                let _ = ev.send(Event::FileReceived {
                    from: who.id,
                    from_name: who.name,
                    name,
                    path: path.to_string_lossy().into_owned(),
                    size,
                });
            }
            _ => return Err(unusable("item kind does not match its content")),
        }
        self.inner.delivered.lock().unwrap().add(&meta);
        Ok(())
    }
}
