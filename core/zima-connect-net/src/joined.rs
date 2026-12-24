//! Being a member of a household: joining, leaving, the signed list, the server's relay.

use super::*;

impl Node {
    /// Relay the server announced (members) or configured (server itself).
    fn desired_relay(&self) -> Option<crate::household::RelaySetting> {
        if let Some(hub) = &self.inner.hub {
            return hub.view().relay;
        }
        self.inner
            .membership
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|m| m.snapshot.relay.clone())
    }

    /// Apply the server's own relay: add it to the endpoint, and drop the public ones if exclusive.
    pub(crate) fn refresh_relay(&self) {
        let node = self.clone();
        tokio::spawn(async move {
            let want = node.desired_relay();
            let prev = node.inner.relay_applied.lock().unwrap().clone();
            if want == prev {
                return;
            }
            let ep = &node.inner.endpoint;
            let public: Vec<RelayUrl> = if node.inner.cfg.internet {
                iroh::defaults::prod::default_relay_map().urls()
            } else {
                Vec::new()
            };
            if let Some(old) = prev.as_ref().and_then(|p| p.url.parse::<RelayUrl>().ok()) {
                ep.remove_relay(&old).await;
            }
            // Back to the defaults, then apply what is wanted.
            for u in &public {
                ep.insert_relay(
                    u.clone(),
                    Arc::new(iroh_relay::RelayConfig::from(u.clone())),
                )
                .await;
            }
            if let Some(w) = &want {
                match w.url.parse::<RelayUrl>() {
                    Ok(u) => {
                        ep.insert_relay(u.clone(), Arc::new(iroh_relay::RelayConfig::new(u, None)))
                            .await;
                        if w.exclusive {
                            for u in &public {
                                ep.remove_relay(u).await;
                            }
                        }
                    }
                    Err(e) => tracing::warn!("bad relay url {}: {e}", w.url),
                }
            }
            *node.inner.relay_applied.lock().unwrap() = want;
        });
    }

    /// Join the household of the server that created `code`.
    pub async fn join(&self, code: &str, user_name: Option<String>) -> Result<HouseholdInfo> {
        let jc = parse_join_code(code)?;
        let hub_id = jc.addr.id;
        let resp = self
            .request(
                jc.addr.clone(),
                Request::Join {
                    code: jc.secret,
                    name: self.device_name(),
                    platform: self.inner.cfg.platform.clone(),
                    user_name: user_name.filter(|n| !n.trim().is_empty()),
                },
                None,
            )
            .await?;
        let signed = match resp {
            Response::Joined { snapshot } => snapshot,
            _ => bail!("unexpected response"),
        };
        let snapshot = signed.open(&hub_id)?;
        if snapshot.device(&self.id().to_string()).is_none() {
            bail!("server did not register this device");
        }
        let m = Membership {
            hub: jc.addr,
            signed,
            snapshot,
        };
        safefile::save_json(&self.inner.cfg.data_dir.join("household.json"), &m)?;
        let name = m.snapshot.household.clone();
        *self.inner.membership.lock().unwrap() = Some(m);
        let _ = self.inner.events.send(Event::Joined { household: name });
        self.inner.wake.notify_one();
        self.household_info().ok_or_else(|| anyhow!("join failed"))
    }

    /// Leave the household (this device only).
    /// Leave the household: tell the server (best effort) and forget it locally.
    pub async fn leave_household_async(&self) {
        let hub = self
            .inner
            .membership
            .lock()
            .unwrap()
            .as_ref()
            .map(|m| m.hub.clone());
        if let Some(hub) = hub {
            let _ = self.request(hub, Request::Leave, None).await;
        }
        self.leave_household();
    }

    /// Forget the household on this device only (does not tell the server).
    pub fn leave_household(&self) {
        let left = self.inner.membership.lock().unwrap().take();
        if let Some(m) = left {
            self.inner.links.close(&m.hub.id);
        }
        if let Err(e) = safefile::remove(&self.inner.cfg.data_dir.join("household.json")) {
            tracing::error!("{e:#}");
        }
        let _ = self
            .inner
            .events
            .send(Event::HouseholdUpdated { member: false });
    }

    pub fn is_joined(&self) -> bool {
        self.inner.membership.lock().unwrap().is_some()
    }

    /// Household overview for the UI.
    pub fn household_info(&self) -> Option<HouseholdInfo> {
        let g = self.inner.membership.lock().unwrap();
        let s = &g.as_ref()?.snapshot;
        let me = s.user_of(&self.id().to_string())?.clone();
        Some(HouseholdInfo {
            household: s.household.clone(),
            version: s.version,
            can_admin: me.role == Role::Owner,
            me,
            users: s.users.clone(),
        })
    }

    /// Fetch the latest household data from the server. `true` if something changed.
    pub async fn sync(&self) -> Result<bool> {
        let (hub, have) = {
            let g = self.inner.membership.lock().unwrap();
            let m = g.as_ref().ok_or_else(|| anyhow!("not joined"))?;
            (m.hub.clone(), m.snapshot.version)
        };
        let answer = self.request(hub, Request::Sync { have }, None).await;
        if let Some(r) = answer
            .as_ref()
            .err()
            .and_then(|e| e.downcast_ref::<Refused>())
        {
            // Servers up to 0.5.5 send no code, only the sentence.
            let old = r.code == Code::Other && r.message.contains("not part of this household");
            if old || r.code == Code::NotMember {
                self.leave_household();
            }
        }
        match answer? {
            Response::Snapshot { snapshot } => {
                self.apply_snapshot(snapshot)?;
                Ok(true)
            }
            Response::NotModified => Ok(false),
            _ => bail!("unexpected response"),
        }
    }

    pub(crate) fn apply_snapshot(&self, signed: SignedSnapshot) -> Result<()> {
        let mut g = self.inner.membership.lock().unwrap();
        let m = g.as_mut().ok_or_else(|| anyhow!("not joined"))?;
        let snapshot = signed.open(&m.hub.id)?;
        if snapshot.version < m.snapshot.version {
            return Ok(()); // never go back in time
        }
        m.signed = signed;
        m.snapshot = snapshot;
        // New rules count at once even if the disk is full; after a restart they are fetched again.
        if let Err(e) = safefile::save_json(&self.inner.cfg.data_dir.join("household.json"), m) {
            tracing::error!("{e:#}");
        }
        drop(g);
        self.refresh_relay();
        let _ = self
            .inner
            .events
            .send(Event::HouseholdUpdated { member: true });
        Ok(())
    }

    /// Owner only: change people, devices or policy on the server.
    /// Returns a join code when the operation was `CreateInvite`.
    pub async fn admin(&self, op: AdminOp) -> Result<Option<String>> {
        if let Some(hub) = &self.inner.hub {
            return self.hub_admin_local(hub, &op, false).await;
        }
        let hub = {
            let g = self.inner.membership.lock().unwrap();
            g.as_ref().ok_or_else(|| anyhow!("not joined"))?.hub.clone()
        };
        match self.request(hub, Request::Admin { op }, None).await? {
            Response::Snapshot { snapshot } => {
                self.apply_snapshot(snapshot)?;
                Ok(None)
            }
            Response::InviteCode { code } => Ok(Some(code)),
            Response::Created { id } => Ok(Some(id)),
            _ => bail!("unexpected response"),
        }
    }
}
