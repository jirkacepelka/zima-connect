//! Who this device knows and what they may do; pairing without a server.

use super::*;

impl Node {
    /// Saved data that turned out damaged at the start and could not be brought back.
    pub fn problems(&self) -> Vec<String> {
        self.inner.problems.clone()
    }

    /// Everyone this device can talk to (household members + direct pairings).
    pub fn contacts(&self) -> Vec<Contact> {
        let me = self.id().to_string();
        let mut out: Vec<Contact> = Vec::new();
        let peers = self.inner.store.lock().unwrap().peers();
        let granted = |p: &Peer| p.caps.clone().unwrap_or_else(|| Cap::ALL.to_vec());
        if let Some(m) = self.inner.membership.lock().unwrap().as_ref() {
            let s = &m.snapshot;
            let my_user = s.device(&me).map(|d| d.user_id.clone());
            for d in s.devices.iter().filter(|d| d.id != me) {
                let caps = match &my_user {
                    Some(mu) => Cap::ALL
                        .into_iter()
                        .filter(|c| s.allowed(mu, &d.user_id, *c))
                        .collect(),
                    None => vec![],
                };
                let direct = peers.iter().find(|p| p.id == d.id);
                out.push(Contact {
                    granted: direct.map(granted),
                    legacy: direct.is_some_and(|p| p.caps.is_none()),
                    id: d.id.clone(),
                    name: d.name.clone(),
                    platform: d.platform.clone(),
                    user_id: Some(d.user_id.clone()),
                    user_name: s.user(&d.user_id).map(|u| u.name.clone()),
                    user_hue: s.user(&d.user_id).and_then(|u| u.hue),
                    mine: my_user.as_deref() == Some(d.user_id.as_str()),
                    direct: false,
                    caps,
                });
            }
        }
        for p in peers {
            if !out.iter().any(|c| c.id == p.id) {
                out.push(Contact {
                    granted: Some(granted(&p)),
                    legacy: p.caps.is_none(),
                    id: p.id,
                    name: p.name,
                    platform: p.platform,
                    user_id: None,
                    user_name: None,
                    user_hue: None,
                    mine: false,
                    direct: true,
                    caps: Cap::ALL.to_vec(),
                });
            }
        }
        out
    }

    /// May this device send `cap` to `peer`? (Household policy; a direct pairing is
    /// checked by the other device.)
    pub(crate) fn can_send(&self, peer_id: &str, cap: Option<Cap>) -> Result<()> {
        if self.inner.store.lock().unwrap().contains(peer_id) {
            return Ok(());
        }
        let g = self.inner.membership.lock().unwrap();
        let s = &g
            .as_ref()
            .ok_or_else(|| anyhow!("unknown device"))?
            .snapshot;
        let to = s.device(peer_id).ok_or_else(|| anyhow!("unknown device"))?;
        let me = s
            .device(&self.id().to_string())
            .ok_or_else(|| anyhow!("this device is no longer in the household"))?;
        if let Some(cap) = cap {
            if !s.allowed(&me.user_id, &to.user_id, cap) {
                bail!("not allowed by your household policy");
            }
        }
        Ok(())
    }

    /// Decide whether `remote` may use `cap` on this device.
    pub(crate) async fn authorize(
        &self,
        remote: &str,
        cap: Option<Cap>,
    ) -> std::result::Result<Who, Refused> {
        let direct = self.inner.store.lock().unwrap().get(remote);
        let refusal = match direct {
            Some(p) if cap.is_none_or(|c| p.may(c)) => {
                return Ok(Who {
                    id: p.id,
                    name: p.name,
                })
            }
            // The household may still allow it.
            Some(_) => Refused::new(
                Code::NotAllowed,
                format!(
                    "{} does not allow this. It can be turned on there, on the page of this device",
                    self.device_name()
                ),
            ),
            None => Refused::new(Code::NotPaired, "not paired"),
        };
        for attempt in 0..2 {
            let r = self.check_household(remote, cap);
            if let Some(Ok(w)) = r {
                return Ok(w);
            }
            if attempt == 1 || !self.is_joined() {
                return r.unwrap_or(Err(refusal));
            }
            // Unknown or denied: our copy may be stale (new device / policy change).
            let _ = self.sync().await;
        }
        Err(Refused::new(Code::NotPaired, "not paired"))
    }

    fn check_household(
        &self,
        remote: &str,
        cap: Option<Cap>,
    ) -> Option<std::result::Result<Who, Refused>> {
        let g = self.inner.membership.lock().unwrap();
        let s = &g.as_ref()?.snapshot;
        let dev = s.device(remote)?;
        let Some(me) = s.device(&self.id().to_string()) else {
            return Some(Err(Refused::new(
                Code::NotAllowed,
                "this device is no longer in the household",
            )));
        };
        if let Some(cap) = cap {
            if !s.allowed(&dev.user_id, &me.user_id, cap) {
                let owner = s
                    .user(&me.user_id)
                    .map(|u| u.name.clone())
                    .unwrap_or_default();
                return Some(Err(Refused::new(
                    Code::NotAllowed,
                    format!("{owner}'s policy does not allow this"),
                )));
            }
        }
        Some(Ok(Who {
            id: dev.id.clone(),
            name: dev.name.clone(),
        }))
    }

    // -- direct pairing (no server) -------------------------------------------

    /// Direct pairs only.
    pub fn peers(&self) -> Vec<Peer> {
        self.inner.store.lock().unwrap().peers()
    }

    /// Choose what a directly paired device may do on this one.
    pub fn set_peer_caps(&self, id: &str, caps: Vec<Cap>) -> Result<()> {
        self.inner.store.lock().unwrap().set_caps(id, caps)
    }

    /// Forget a direct pairing.
    pub fn unpair(&self, id: &str) -> Result<()> {
        self.inner.store.lock().unwrap().remove(id)?;
        if let Ok(id) = id.parse() {
            self.inner.links.close(&id);
        }
        Ok(())
    }

    /// Create a one-time pairing ticket (valid 15 min) to show to another device.
    pub async fn pairing_ticket(&self) -> Result<String> {
        if self.inner.cfg.internet {
            // Wait briefly so the ticket contains the home relay.
            let _ =
                tokio::time::timeout(Duration::from_secs(5), self.inner.endpoint.online()).await;
        }
        let mut raw = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut raw);
        let secret: String = raw.iter().map(|x| format!("{x:02x}")).collect();
        {
            let mut p = self.inner.pending.lock().unwrap();
            p.retain(|_, t| t.elapsed() < TICKET_TTL);
            p.insert(secret.clone(), Instant::now());
        }
        let t = Ticket {
            addr: self.shareable_addr(),
            secret,
        };
        let json = serde_json::to_vec(&t)?;
        Ok(format!(
            "{TICKET_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        ))
    }

    /// Keep codes short: relay + a few IPv4 addresses are enough; everything
    /// else (IPv6, virtual adapters) is found through mDNS / address lookup.
    pub(crate) fn shareable_addr(&self) -> EndpointAddr {
        let full = self.inner.endpoint.addr();
        let mut addr = EndpointAddr::new(full.id);
        for r in full.relay_urls() {
            addr = addr.with_relay_url(r.clone());
        }
        for ip in full.ip_addrs().filter(|a| a.is_ipv4()).take(3) {
            addr = addr.with_ip_addr(*ip);
        }
        addr
    }

    /// Pair with the device that produced `ticket`.
    pub async fn pair(&self, ticket: &str) -> Result<Peer> {
        let t = parse_ticket(ticket)?;
        let id = t.addr.id;
        if id == self.id() {
            bail!("cannot pair with itself");
        }
        let req = Request::Pair {
            secret: t.secret,
            name: self.device_name(),
            platform: self.inner.cfg.platform.clone(),
        };
        let answer = self.request(t.addr, req, None).await;
        let answer = answer.map_err(|e| match e.downcast::<Refused>() {
            Ok(r) => Refused::new(r.code, format!("pairing refused: {}", r.message)).into(),
            Err(e) => e,
        });
        match answer? {
            Response::PairOk { name, platform } => {
                let peer = Peer {
                    id: id.to_string(),
                    name,
                    platform,
                    caps: None,
                };
                self.inner.store.lock().unwrap().add(peer.clone())?;
                let _ = self.inner.events.send(Event::Paired { peer: peer.clone() });
                Ok(peer)
            }
            _ => bail!("unexpected response"),
        }
    }
}
