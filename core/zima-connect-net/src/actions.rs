//! What this device asks other devices for.

use super::*;

impl Node {
    /// Round-trip time to a peer; also the "is online" check.
    pub async fn ping(&self, peer_id: &str) -> Result<Duration> {
        let start = Instant::now();
        self.expect_ok(
            self.request_peer(peer_id, Request::Ping, None, None)
                .await?,
        )?;
        Ok(start.elapsed())
    }

    /// Send clipboard text to a peer (sealed and kept on the server if the peer is offline).
    pub async fn send_clipboard(&self, peer_id: &str, text: String) -> Result<Delivery> {
        let req = Request::Clipboard { text: text.clone() };
        self.deliver(peer_id, Cap::Clipboard, req, Payload::Clipboard { text })
            .await
    }

    /// Make the peer ring (live only; a queued ring would be useless).
    pub async fn ring(&self, peer_id: &str) -> Result<()> {
        self.expect_ok(
            self.request_peer(peer_id, Request::Ring, Some(Cap::Ring), None)
                .await?,
        )
    }

    /// Open a link on the peer's device (live only).
    pub async fn send_url(&self, peer_id: &str, url: &str) -> Result<()> {
        let u = url.trim();
        if !(u.starts_with("http://") || u.starts_with("https://")) {
            bail!("only web links can be sent");
        }
        self.expect_ok(
            self.request_peer(
                peer_id,
                Request::OpenUrl { url: u.to_string() },
                Some(Cap::Clipboard),
                None,
            )
            .await?,
        )
    }

    /// Tell the peer this device's battery level (live only).
    pub async fn send_battery(&self, peer_id: &str, percent: u8, charging: bool) -> Result<()> {
        self.expect_ok(
            self.request_peer(
                peer_id,
                Request::Battery { percent, charging },
                Some(Cap::Status),
                None,
            )
            .await?,
        )
    }

    /// Control the peer: touchpad, keys, media (live only).
    pub async fn send_remote(&self, peer_id: &str, input: RemoteInput) -> Result<()> {
        self.expect_ok(
            self.request_peer(peer_id, Request::Remote { input }, Some(Cap::Remote), None)
                .await?,
        )
    }

    // -- text messages (SMS of a phone) ----------------------------------------------

    /// Ask a phone for its conversations, one conversation, or send a message through it.
    pub async fn sms(&self, peer_id: &str, op: SmsOp) -> Result<serde_json::Value> {
        match self
            .request_peer(peer_id, Request::Sms { op }, Some(Cap::Sms), None)
            .await?
        {
            Response::Json { value } => Ok(value),
            Response::Ok => Ok(serde_json::Value::Null),
            _ => bail!("unexpected response"),
        }
    }

    /// The phone's app answers a question that arrived as `Event::SmsRequest`.
    pub fn sms_reply(&self, req_id: u64, value: serde_json::Value) -> Result<()> {
        let tx = self.inner.rpc.lock().unwrap().remove(&req_id);
        match tx {
            Some(tx) => {
                let _ = tx.send(value);
                Ok(())
            }
            None => bail!("the question is no longer open"),
        }
    }

    /// Tell one of your other devices about a text message that just arrived on this phone.
    pub async fn sms_push(
        &self,
        peer_id: &str,
        address: &str,
        name: Option<String>,
        body: &str,
    ) -> Result<()> {
        let req = Request::SmsPush {
            address: address.into(),
            name,
            body: body.chars().take(2000).collect(),
        };
        self.expect_ok(
            self.request_peer(peer_id, req, Some(Cap::Sms), None)
                .await?,
        )
    }

    // -- phone calls (through a phone's SIM) ---------------------------------------

    /// Use a phone's line from here: dial, answer, decline, hang up, mute, or ask its state.
    pub async fn phone(&self, peer_id: &str, op: PhoneOp) -> Result<serde_json::Value> {
        match self
            .request_peer(peer_id, Request::Phone { op }, Some(Cap::Calls), None)
            .await?
        {
            Response::Json { value } => Ok(value),
            Response::Ok => Ok(serde_json::Value::Null),
            _ => bail!("unexpected response"),
        }
    }

    /// Browse the files another device shares.
    pub async fn files(&self, peer_id: &str, op: FilesOp) -> Result<serde_json::Value> {
        match self
            .request_peer(peer_id, Request::Files { op }, Some(Cap::Storage), None)
            .await?
        {
            Response::Json { value } => Ok(value),
            Response::Ok => Ok(serde_json::Value::Null),
            _ => bail!("unexpected response"),
        }
    }

    /// The app answers a request that arrived as `Event::FilesRequest`.
    pub fn files_reply(&self, req_id: u64, value: serde_json::Value) -> Result<()> {
        self.sms_reply(req_id, value)
    }

    /// See or control a phone's screen from here.
    pub async fn screen(&self, peer_id: &str, op: ScreenOp) -> Result<serde_json::Value> {
        match self
            .request_peer(peer_id, Request::Screen { op }, Some(Cap::Screen), None)
            .await?
        {
            Response::Json { value } => Ok(value),
            Response::Ok => Ok(serde_json::Value::Null),
            _ => bail!("unexpected response"),
        }
    }

    /// The phone's app answers a request that arrived as `Event::ScreenRequest`.
    pub fn screen_reply(&self, req_id: u64, value: serde_json::Value) -> Result<()> {
        self.sms_reply(req_id, value)
    }

    /// The phone's app answers a request that arrived as `Event::PhoneRequest`.
    pub fn phone_reply(&self, req_id: u64, value: serde_json::Value) -> Result<()> {
        self.sms_reply(req_id, value)
    }

    /// Tell one of your other devices that this phone's call state changed.
    pub async fn phone_push(
        &self,
        peer_id: &str,
        state: &str,
        number: &str,
        name: Option<String>,
    ) -> Result<()> {
        let req = Request::PhonePush {
            state: state.into(),
            number: number.chars().take(64).collect(),
            name,
        };
        self.expect_ok(
            self.request_peer(peer_id, req, Some(Cap::Calls), None)
                .await?,
        )
    }

    /// Stop a ring started with [`Node::ring`].
    pub async fn ring_stop(&self, peer_id: &str) -> Result<()> {
        self.expect_ok(
            self.request_peer(peer_id, Request::RingStop, Some(Cap::Ring), None)
                .await?,
        )
    }

    /// Mirror a notification to a peer (sealed and kept on the server if the peer is offline).
    pub async fn send_notification(
        &self,
        peer_id: &str,
        app: &str,
        title: &str,
        body: &str,
    ) -> Result<Delivery> {
        let req = Request::Notify {
            app: app.into(),
            title: title.into(),
            body: body.into(),
        };
        let payload = Payload::Notify {
            app: app.into(),
            title: title.into(),
            body: body.into(),
        };
        self.deliver(peer_id, Cap::Notifications, req, payload)
            .await
    }

    /// Stream a file to a peer (sealed and kept on the server if the peer is offline).
    pub async fn send_file(&self, peer_id: &str, path: &Path) -> Result<Delivery> {
        let meta = tokio::fs::metadata(path).await.context("reading file")?;
        let size = meta.len();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| anyhow!("bad file name"))?
            .to_string();
        let file = tokio::fs::File::open(path).await?;
        let req = Request::File {
            name: name.clone(),
            size,
        };
        match self
            .request_peer(
                peer_id,
                req,
                Some(Cap::Files),
                Some(Body::Plain(file, size)),
            )
            .await
        {
            Ok(r) => {
                self.expect_ok(r)?;
                Ok(Delivery::Delivered)
            }
            Err(e) if self.should_queue(peer_id, &e) => {
                let rcpt: EndpointId = peer_id.parse().map_err(|e| anyhow!("bad peer id: {e}"))?;
                let sealer = seal::Sealer::new(&rcpt)?;
                let payload = Payload::File {
                    name,
                    size,
                    body: seal::header_hash(&sealer.header),
                };
                let file = tokio::fs::File::open(path).await?;
                let body = Body::Sealed {
                    file,
                    size,
                    sealer: Box::new(sealer),
                };
                self.deposit(peer_id, Kind::File, payload, Some(body)).await
            }
            Err(e) => Err(e),
        }
    }

    /// Try the device directly; if it is offline hand the sealed item to the server.
    async fn deliver(
        &self,
        peer_id: &str,
        cap: Cap,
        req: Request,
        payload: Payload,
    ) -> Result<Delivery> {
        match self.request_peer(peer_id, req, Some(cap), None).await {
            Ok(r) => {
                self.expect_ok(r)?;
                Ok(Delivery::Delivered)
            }
            Err(e) if self.should_queue(peer_id, &e) => {
                let kind = if cap == Cap::Notifications {
                    Kind::Notify
                } else {
                    Kind::Clipboard
                };
                self.deposit(peer_id, kind, payload, None).await
            }
            Err(e) => Err(e),
        }
    }

    fn expect_ok(&self, r: Response) -> Result<()> {
        match r {
            Response::Ok => Ok(()),
            _ => bail!("unexpected response"),
        }
    }

    async fn request_peer(
        &self,
        peer_id: &str,
        req: Request,
        cap: Option<Cap>,
        body: Option<Body>,
    ) -> Result<Response> {
        self.can_send(peer_id, cap)?;
        let id = links::peer_id(peer_id)?;
        self.request(EndpointAddr::from(id), req, body).await
    }
}
