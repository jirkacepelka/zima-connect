//! What the household server does: dashboard, membership, queue and shelf for others.

use super::*;

impl Node {
    /// Relay(s) this device is currently reachable through.
    pub fn relay_urls(&self) -> Vec<String> {
        self.inner
            .endpoint
            .addr()
            .relay_urls()
            .map(|u| u.to_string())
            .collect()
    }

    /// Public IPv4 addresses this device was seen on (hint for the relay setup).
    pub fn public_ips(&self) -> Vec<String> {
        self.inner
            .endpoint
            .addr()
            .ip_addrs()
            .filter_map(|a| match a.ip() {
                std::net::IpAddr::V4(v)
                    if !(v.is_private()
                        || v.is_loopback()
                        || v.is_link_local()
                        || v.is_unspecified()) =>
                {
                    Some(v.to_string())
                }
                _ => None,
            })
            .collect()
    }

    /// Server dashboard data (only on a hub node).
    pub fn hub_dashboard(&self) -> Option<HubDashboard> {
        let hub = self.inner.hub.as_ref()?;
        let v = hub.view();
        Some(HubDashboard {
            id: self.id().to_string(),
            household: v.household,
            version: v.version,
            users: v.users,
            devices: v.devices,
            rules: v.rules,
            relay: v.relay,
            invites: v
                .invites
                .into_iter()
                .map(|i| InviteOut {
                    user: i.user.clone(),
                    code: self.wrap_join_code(&i.secret),
                    secret: i.secret.clone(),
                    label: i.label,
                    expires: i.expires,
                })
                .collect(),
        })
    }

    /// Server dashboard: is this household device reachable right now? (round-trip ms)
    pub async fn hub_probe(&self, device_id: &str) -> Option<u64> {
        let id: EndpointId = device_id.parse().ok()?;
        let start = Instant::now();
        // Any reply (even "not paired", the hub is no member) proves the device is online.
        match self
            .request(EndpointAddr::from(id), Request::Ping, None)
            .await
        {
            Err(e) if e.downcast_ref::<Refused>().is_none() => None,
            _ => Some(start.elapsed().as_millis() as u64),
        }
    }

    /// Server dashboard: (items waiting, bytes of files waiting) in the offline queue.
    pub fn hub_mailbox_stats(&self) -> Option<(usize, u64)> {
        self.inner.mailbox.as_ref().map(|m| m.stats())
    }

    /// Server dashboard: apply an operation directly.
    pub async fn hub_admin(&self, op: AdminOp) -> Result<Option<String>> {
        let hub = self
            .inner
            .hub
            .as_ref()
            .ok_or_else(|| anyhow!("not a household server"))?;
        self.hub_admin_local(hub, &op, true).await
    }

    pub(crate) async fn hub_admin_local(
        &self,
        hub: &HubCore,
        op: &AdminOp,
        admin: bool,
    ) -> Result<Option<String>> {
        let outcome = if admin {
            hub.apply_as_admin(op)?
        } else {
            hub.apply(op)?
        };
        self.refresh_relay();
        self.announce_changes();
        match outcome {
            Outcome::Invite(secret) => Ok(Some(self.wrap_join_code(&secret))),
            Outcome::Created(id) => Ok(Some(id)),
            Outcome::Changed => Ok(None),
        }
    }

    fn wrap_join_code(&self, secret: &str) -> String {
        let jc = JoinCode {
            addr: self.shareable_addr(),
            secret: secret.to_string(),
        };
        let json = serde_json::to_vec(&jc).unwrap_or_default();
        format!(
            "{JOIN_PREFIX}{}",
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(json)
        )
    }

    // -- contacts and authorisation ------------------------------------------

    /// Server dashboard: everything on the shelf.
    pub fn hub_shelf(&self) -> Option<Vec<ShelfItem>> {
        self.inner.shelf.as_ref().map(|s| s.all())
    }

    /// Server dashboard: remove a shelf item.
    pub fn hub_shelf_delete(&self, id: &str) {
        if let Some(s) = &self.inner.shelf {
            s.remove(id);
        }
    }

    pub(crate) async fn handle_mailbox_request<R: tokio::io::AsyncRead + Unpin>(
        &self,
        req: &Request,
        recv: &mut R,
        remote: &str,
    ) -> Result<(Response, Option<PathBuf>)> {
        let (Some(hub), Some(mb)) = (self.inner.hub.as_ref(), self.inner.mailbox.as_ref()) else {
            return Ok((
                Response::refuse(
                    Code::UnknownRequest,
                    "this device is not a household server",
                ),
                None,
            ));
        };
        let err = |code, m: &str| (Response::refuse(code, m), None);
        Ok(match req {
            Request::Deposit { to, item } => {
                let cap = match item.kind {
                    Kind::Clipboard => Cap::Clipboard,
                    Kind::Notify => Cap::Notifications,
                    Kind::File => Cap::Files,
                };
                let from_name = match hub.check_deposit(remote, to, cap) {
                    Ok(n) => n,
                    Err(e) => return Ok((Response::failed(e), None)),
                };
                let entry = match mb.reserve(to, remote, &from_name, item.clone()) {
                    Ok(e) => e,
                    Err(e) => return Ok((Response::failed(e), None)),
                };
                if entry.item.is_file() {
                    // Sealed bytes: the server stores what it cannot read.
                    let size = entry.item.size;
                    if let Err(e) = store(&mb.data_path(&entry.id), size, recv).await {
                        return Ok((Response::failed(e), None));
                    }
                }
                mb.commit(&entry)?;
                if let Ok(id) = to.parse() {
                    self.announce(self.inner.links.live(&id).into_iter().collect());
                }
                (Response::Queued, None)
            }
            Request::Inbox => (
                Response::Inbox {
                    entries: mb.for_device(remote),
                },
                None,
            ),
            Request::Fetch { id } => match mb.get(id, remote) {
                Some(entry) => {
                    let data = entry.item.is_file().then(|| mb.data_path(&entry.id));
                    (Response::Entry { entry }, data)
                }
                None => err(Code::NotFound, "item not found"),
            },
            Request::Ack { id } => {
                if mb.get(id, remote).is_some() {
                    mb.remove(id);
                }
                (Response::Ok, None)
            }
            _ => err(Code::UnknownRequest, "unexpected request"),
        })
    }

    pub(crate) async fn handle_shelf_request<R: tokio::io::AsyncRead + Unpin>(
        &self,
        req: &Request,
        recv: &mut R,
        remote: &str,
    ) -> Result<(Response, Option<PathBuf>)> {
        let (Some(hub), Some(shelf)) = (self.inner.hub.as_ref(), self.inner.shelf.as_ref()) else {
            return Ok((
                Response::refuse(
                    Code::UnknownRequest,
                    "this device is not a household server",
                ),
                None,
            ));
        };
        let err = |code, m: &str| (Response::refuse(code, m), None);
        let snap = hub.snapshot();
        let Some(me) = snap.device(remote) else {
            return Ok(err(Code::NotMember, "device is not part of this household"));
        };
        let my_user = me.user_id.clone();
        Ok(match req {
            Request::ShelfPut { name, size, .. } => {
                let Some(user) = snap.user(&my_user) else {
                    return Ok(err(Code::NotFound, "unknown person"));
                };
                let item = match shelf.reserve(
                    name,
                    *size,
                    &my_user,
                    &user.name,
                    remote,
                    shelf::Audience::default(),
                ) {
                    Ok(i) => i,
                    Err(e) => return Ok((Response::failed(e), None)),
                };
                if let Err(e) = store(&shelf.data_path(&item.id), *size, recv).await {
                    return Ok((Response::failed(e), None));
                }
                shelf.commit(&item)?;
                (Response::ShelfItem { item }, None)
            }
            Request::ShelfList => {
                shelf.prune();
                let items = shelf
                    .all()
                    .into_iter()
                    .filter(|i| i.visible_to(&my_user))
                    .map(|mut i| {
                        i.mine = i.owner_user == my_user;
                        i
                    })
                    .collect();
                (Response::Shelf { items }, None)
            }
            Request::ShelfGet { id } => match shelf.get(id) {
                Some(item) if item.visible_to(&my_user) => {
                    let p = shelf.data_path(&item.id);
                    (Response::ShelfItem { item }, Some(p))
                }
                _ => err(Code::NotFound, "not on the shelf"),
            },
            Request::ShelfDelete { id } => match shelf.get(id) {
                Some(item) if item.owner_user == my_user || hub.is_owner(remote) => {
                    shelf.remove(&item.id);
                    (Response::Ok, None)
                }
                _ => err(Code::NotFound, "not on the shelf"),
            },
            _ => err(Code::UnknownRequest, "unexpected request"),
        })
    }

    pub(crate) fn handle_hub_request(&self, req: &Request, remote: &str) -> Response {
        let Some(hub) = self.inner.hub.as_ref() else {
            return Response::refuse(
                Code::UnknownRequest,
                "this device is not a household server",
            );
        };
        let err = Response::failed;
        match req {
            Request::Join {
                code,
                name,
                platform,
                user_name,
            } => match hub.join(code, remote, name, platform, user_name.as_deref()) {
                Ok(s) => Response::Joined { snapshot: s },
                Err(e) => err(e),
            },
            Request::Leave => match hub.leave(remote) {
                Ok(()) => Response::Ok,
                Err(e) => err(e),
            },
            Request::Rename { name } => {
                match hub.rename_device(remote, name).and_then(|_| hub.signed()) {
                    Ok(s) => Response::Snapshot { snapshot: s },
                    Err(e) => err(e),
                }
            }
            Request::Color { hue } => {
                match hub.set_my_color(remote, *hue).and_then(|_| hub.signed()) {
                    Ok(s) => Response::Snapshot { snapshot: s },
                    Err(e) => err(e),
                }
            }
            Request::Sync { have } => match hub.sync(remote, *have) {
                Ok(Some(s)) => Response::Snapshot { snapshot: s },
                Ok(None) => Response::NotModified,
                Err(e) => err(e),
            },
            Request::Admin { op } => {
                if !hub.is_owner(remote) {
                    return Response::refuse(
                        Code::NotAllowed,
                        "only the owner can change the household",
                    );
                }
                match hub.apply(op) {
                    Ok(Outcome::Created(id)) => Response::Created { id },
                    Ok(Outcome::Invite(secret)) => Response::InviteCode {
                        code: self.wrap_join_code(&secret),
                    },
                    Ok(Outcome::Changed) => {
                        self.refresh_relay();
                        match hub.signed() {
                            Ok(s) => Response::Snapshot { snapshot: s },
                            Err(e) => err(e),
                        }
                    }
                    Err(e) => err(e),
                }
            }
            _ => Response::refuse(Code::UnknownRequest, "unexpected request"),
        }
    }
}

/// Server: store what follows a request as `path`, complete or not at all.
pub(crate) async fn store<R: tokio::io::AsyncRead + Unpin>(
    path: &Path,
    size: u64,
    recv: &mut R,
) -> Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let mut file = Receiving::begin(dir, "upload", size).await?;
    file.fill(recv, size).await?;
    file.finish_as(path).await
}
