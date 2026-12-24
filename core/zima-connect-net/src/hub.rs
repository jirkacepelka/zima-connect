//! Hub-side household state: users, devices, invites, policy. Persisted as JSON.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};

use crate::household::{
    pick_hue, AdminOp, Device, RelaySetting, Role, Rule, SignedSnapshot, Snapshot, User,
};
use crate::proto::{Code, Refused};
use crate::safefile;

const INVITE_TTL_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Clone, Serialize, Deserialize)]
enum InviteTarget {
    NewUser { name: Option<String>, role: Role },
    Existing { user_id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Invite {
    target: InviteTarget,
    expires: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct HubData {
    household: String,
    version: u64,
    users: Vec<User>,
    devices: Vec<Device>,
    rules: Vec<Rule>,
    invites: HashMap<String, Invite>,
    #[serde(default)]
    relay: Option<RelaySetting>,
}

/// Pending invite as shown in the dashboard.
#[derive(Debug, Clone, Serialize)]
pub struct InviteView {
    pub secret: String,
    /// Human description, e.g. "new person: Mom" or "device for Jiří".
    pub label: String,
    pub expires: u64,
    /// The person this invitation adds a device for (None = a new person).
    pub user: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HubView {
    pub household: String,
    pub version: u64,
    pub users: Vec<User>,
    pub devices: Vec<Device>,
    pub rules: Vec<Rule>,
    pub invites: Vec<InviteView>,
    pub relay: Option<RelaySetting>,
}

/// Result of an admin operation.
pub enum Outcome {
    Changed,
    /// Secret of a freshly created invite (the node wraps it into a join code).
    Invite(String),
    /// Id of a freshly created person.
    Created(String),
}

pub struct HubCore {
    path: PathBuf,
    key: SecretKey,
    data: Mutex<HubData>,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn rand_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

impl HubCore {
    pub fn load(path: PathBuf, key: SecretKey, household: &str) -> Result<Self> {
        // Never start with an empty household because the file is damaged: every device would be
        // told that it does not belong here and would forget the household.
        let mut data: HubData = safefile::load_json(&path)
            .context("the household cannot be loaded; restore the file from a backup")?
            .unwrap_or_default();
        if data.household.is_empty() {
            data.household = household.to_string();
        }
        let hub = Self {
            path,
            key,
            data: Mutex::new(data),
        };
        hub.give_everyone_a_colour()?;
        hub.prune_and_bootstrap()?;
        Ok(hub)
    }

    /// People created before colours existed get one, and people who ended up with the same
    /// colour as somebody before them get a different one.
    fn give_everyone_a_colour(&self) -> Result<()> {
        let mut d = self.data.lock().unwrap();
        let mut changed = false;
        let mut done: Vec<User> = Vec::new();
        for i in 0..d.users.len() {
            let mut u = d.users[i].clone();
            if u.hue.is_none() || done.iter().any(|x| x.hue == u.hue) {
                u.hue = Some(pick_hue(&done));
                d.users[i].hue = u.hue;
                changed = true;
            }
            done.push(u);
        }
        if changed {
            d.version += 1;
            self.save(&mut d)?;
        }
        Ok(())
    }

    /// Save the change, or take it back: only what is on the disk counts.
    fn save(&self, d: &mut HubData) -> Result<()> {
        safefile::save_json(&self.path, d).inspect_err(|_| {
            if let Ok(Some(old)) = safefile::load_json(&self.path) {
                *d = old;
            }
        })
    }

    /// Drop expired invites.
    fn prune_and_bootstrap(&self) -> Result<()> {
        let mut d = self.data.lock().unwrap();
        let t = now();
        d.invites.retain(|_, i| i.expires > t);
        self.save(&mut d)
    }

    fn snapshot_of(&self, d: &HubData) -> Snapshot {
        Snapshot {
            version: d.version,
            household: d.household.clone(),
            hub: self.key.public().to_string(),
            users: d.users.clone(),
            devices: d.devices.clone(),
            rules: d.rules.clone(),
            relay: d.relay.clone(),
        }
    }

    pub fn version(&self) -> u64 {
        self.data.lock().unwrap().version
    }

    /// Current household data (policy lookups).
    pub fn snapshot(&self) -> Snapshot {
        let d = self.data.lock().unwrap();
        self.snapshot_of(&d)
    }

    pub fn signed(&self) -> Result<SignedSnapshot> {
        let d = self.data.lock().unwrap();
        SignedSnapshot::sign(&self.snapshot_of(&d), &self.key)
    }

    pub fn view(&self) -> HubView {
        let mut d = self.data.lock().unwrap();
        let t = now();
        d.invites.retain(|_, i| i.expires > t);
        let mut invites: Vec<InviteView> = d
            .invites
            .iter()
            .map(|(s, i)| InviteView {
                secret: s.clone(),
                expires: i.expires,
                user: match &i.target {
                    InviteTarget::Existing { user_id } => Some(user_id.clone()),
                    _ => None,
                },
                label: match &i.target {
                    InviteTarget::NewUser {
                        name,
                        role: Role::Owner,
                    } => {
                        format!(
                            "setup: first owner{}",
                            name.as_ref().map(|n| format!(" ({n})")).unwrap_or_default()
                        )
                    }
                    InviteTarget::NewUser { name, .. } => {
                        format!(
                            "new person: {}",
                            name.clone().unwrap_or_else(|| "(named at join)".into())
                        )
                    }
                    InviteTarget::Existing { user_id } => {
                        let n = d
                            .users
                            .iter()
                            .find(|u| &u.id == user_id)
                            .map(|u| u.name.clone())
                            .unwrap_or_default();
                        format!("new device for {n}")
                    }
                },
            })
            .collect();
        invites.sort_by_key(|i| i.expires);
        HubView {
            household: d.household.clone(),
            version: d.version,
            users: d.users.clone(),
            devices: d.devices.clone(),
            rules: d.rules.clone(),
            invites,
            relay: d.relay.clone(),
        }
    }

    pub fn is_owner(&self, id: &str) -> bool {
        let d = self.data.lock().unwrap();
        d.devices
            .iter()
            .find(|x| x.id == id)
            .and_then(|x| d.users.iter().find(|u| u.id == x.user_id))
            .map(|u| u.role == Role::Owner)
            .unwrap_or(false)
    }

    /// May `from` queue `cap` for `to`? Returns the sender's device name.
    pub fn check_deposit(
        &self,
        from: &str,
        to: &str,
        cap: crate::household::Cap,
    ) -> Result<String> {
        let d = self.data.lock().unwrap();
        let snap = self.snapshot_of(&d);
        let f = snap.device(from).ok_or_else(|| {
            anyhow!(Refused::new(
                Code::NotMember,
                "device is not part of this household"
            ))
        })?;
        let t = snap
            .device(to)
            .ok_or_else(|| anyhow!(Refused::new(Code::NotFound, "unknown device")))?;
        if !snap.allowed(&f.user_id, &t.user_id, cap) {
            bail!(Refused::new(
                Code::NotAllowed,
                "not allowed by your household policy"
            ));
        }
        Ok(f.name.clone())
    }

    /// A device joins using an invite secret.
    pub fn join(
        &self,
        secret: &str,
        device_id: &str,
        name: &str,
        platform: &str,
        user_name: Option<&str>,
    ) -> Result<SignedSnapshot> {
        let mut d = self.data.lock().unwrap();
        let invite = d
            .invites
            .get(secret)
            .cloned()
            .ok_or_else(|| anyhow!(Refused::new(Code::BadCode, "invalid or expired invite")))?;
        if invite.expires <= now() {
            d.invites.remove(secret);
            bail!(Refused::new(Code::BadCode, "invalid or expired invite"));
        }
        let user_id = match invite.target {
            InviteTarget::Existing { user_id } => {
                if !d.users.iter().any(|u| u.id == user_id) {
                    bail!("the person for this invite no longer exists");
                }
                user_id
            }
            InviteTarget::NewUser {
                name: invited,
                role,
            } => {
                let uname = invited
                    .or_else(|| user_name.map(str::to_string))
                    .filter(|n| !n.trim().is_empty())
                    .unwrap_or_else(|| name.to_string());
                let id = rand_hex(4);
                let hue = Some(pick_hue(&d.users));
                d.users.push(User {
                    id: id.clone(),
                    name: uname.trim().to_string(),
                    role,
                    hue,
                });
                id
            }
        };
        d.invites.remove(secret);
        d.devices.retain(|x| x.id != device_id);
        d.devices.push(Device {
            id: device_id.to_string(),
            user_id,
            name: name.to_string(),
            platform: platform.to_string(),
        });
        d.version += 1;
        self.save(&mut d)?;
        SignedSnapshot::sign(&self.snapshot_of(&d), &self.key)
    }

    /// Latest snapshot if newer than `have`.
    pub fn sync(&self, device_id: &str, have: u64) -> Result<Option<SignedSnapshot>> {
        let d = self.data.lock().unwrap();
        if !d.devices.iter().any(|x| x.id == device_id) {
            bail!(Refused::new(
                Code::NotMember,
                "device is not part of this household"
            ));
        }
        if d.version <= have {
            return Ok(None);
        }
        Ok(Some(SignedSnapshot::sign(
            &self.snapshot_of(&d),
            &self.key,
        )?))
    }

    /// Apply an admin operation (authorisation is checked by the caller).
    pub fn apply(&self, op: &AdminOp) -> Result<Outcome> {
        self.apply_with(op, false)
    }

    /// Same, for the server administrator (dashboard): safety guards for owner devices are lifted,
    /// e.g. to remove a lost owner phone.
    pub fn apply_as_admin(&self, op: &AdminOp) -> Result<Outcome> {
        self.apply_with(op, true)
    }

    /// The person using `device_id` picks their own colour.
    pub fn set_my_color(&self, device_id: &str, hue: u16) -> Result<()> {
        if hue >= 360 {
            bail!("colour out of range");
        }
        let mut d = self.data.lock().unwrap();
        let Some(user_id) = d
            .devices
            .iter()
            .find(|x| x.id == device_id)
            .map(|x| x.user_id.clone())
        else {
            bail!(Refused::new(Code::NotMember, "not part of this household"))
        };
        if let Some(u) = d.users.iter_mut().find(|u| u.id == user_id) {
            u.hue = Some(hue);
            d.version += 1;
            self.save(&mut d)?;
        }
        Ok(())
    }

    /// A device renames itself.
    pub fn rename_device(&self, device_id: &str, name: &str) -> Result<()> {
        let n: String = name.trim().chars().take(40).collect();
        if n.is_empty() {
            bail!("name cannot be empty");
        }
        let mut d = self.data.lock().unwrap();
        let Some(x) = d.devices.iter_mut().find(|x| x.id == device_id) else {
            bail!(Refused::new(Code::NotMember, "not part of this household"))
        };
        if x.name != n {
            x.name = n;
            d.version += 1;
            self.save(&mut d)?;
        }
        Ok(())
    }

    /// A device removes itself.
    pub fn leave(&self, device_id: &str) -> Result<()> {
        let mut d = self.data.lock().unwrap();
        let before = d.devices.len();
        d.devices.retain(|x| x.id != device_id);
        if d.devices.len() != before {
            d.version += 1;
            self.save(&mut d)?;
        }
        Ok(())
    }

    fn apply_with(&self, op: &AdminOp, admin: bool) -> Result<Outcome> {
        let mut d = self.data.lock().unwrap();
        let outcome = match op {
            AdminOp::CreateInvite {
                user_id,
                new_user_name,
            } => {
                let target = match user_id {
                    Some(u) => {
                        if !d.users.iter().any(|x| &x.id == u) {
                            bail!(Refused::new(Code::NotFound, "unknown person"));
                        }
                        InviteTarget::Existing { user_id: u.clone() }
                    }
                    None => InviteTarget::NewUser {
                        name: new_user_name.clone().filter(|n| !n.trim().is_empty()),
                        role: Role::Member,
                    },
                };
                let secret = rand_hex(16);
                d.invites.insert(
                    secret.clone(),
                    Invite {
                        target,
                        expires: now() + INVITE_TTL_SECS,
                    },
                );
                self.save(&mut d)?; // invites don't change the signed snapshot
                return Ok(Outcome::Invite(secret));
            }
            AdminOp::SetRule {
                from_user,
                to_user,
                cap,
                allow,
            } => {
                self.check_users(&d, &[from_user, to_user])?;
                d.rules.retain(|r| {
                    !(r.from_user == *from_user && r.to_user == *to_user && r.cap == *cap)
                });
                d.rules.push(Rule {
                    from_user: from_user.clone(),
                    to_user: to_user.clone(),
                    cap: *cap,
                    allow: *allow,
                });
                Outcome::Changed
            }
            AdminOp::ClearRule {
                from_user,
                to_user,
                cap,
            } => {
                d.rules.retain(|r| {
                    !(r.from_user == *from_user && r.to_user == *to_user && r.cap == *cap)
                });
                Outcome::Changed
            }
            AdminOp::RemoveDevice { id } => {
                let owner_dev = d
                    .devices
                    .iter()
                    .find(|x| &x.id == id)
                    .map(|x| x.user_id.clone());
                let Some(uid) = owner_dev else {
                    bail!(Refused::new(Code::NotFound, "unknown device"))
                };
                let owner_devices = d.devices.iter().filter(|x| x.user_id == uid).count();
                let is_owner = d.users.iter().any(|u| u.id == uid && u.role == Role::Owner);
                if is_owner && owner_devices == 1 && !admin {
                    bail!("cannot remove the last device of the owner");
                }
                d.devices.retain(|x| &x.id != id);
                Outcome::Changed
            }
            AdminOp::RemoveUser { id } => {
                let Some(u) = d.users.iter().find(|u| &u.id == id) else {
                    bail!(Refused::new(Code::NotFound, "unknown person"))
                };
                if u.role == Role::Owner && !admin {
                    bail!("only the server administrator can remove a manager");
                }
                d.users.retain(|u| &u.id != id);
                d.devices.retain(|x| &x.user_id != id);
                d.rules.retain(|r| &r.from_user != id && &r.to_user != id);
                Outcome::Changed
            }
            AdminOp::CreateUser { name } => {
                let n = name.trim();
                if n.is_empty() {
                    bail!("name cannot be empty");
                }
                if d.users.iter().any(|u| u.name.eq_ignore_ascii_case(n)) {
                    bail!("a person with this name already exists");
                }
                let role = if d.users.is_empty() {
                    Role::Owner
                } else {
                    Role::Member
                };
                let id = rand_hex(4);
                let hue = Some(pick_hue(&d.users));
                d.users.push(User {
                    id: id.clone(),
                    name: n.to_string(),
                    role,
                    hue,
                });
                d.version += 1;
                self.save(&mut d)?;
                return Ok(Outcome::Created(id));
            }
            AdminOp::SetRole { id, owner } => {
                let Some(u) = d.users.iter_mut().find(|u| &u.id == id) else {
                    bail!(Refused::new(Code::NotFound, "unknown person"))
                };
                u.role = if *owner { Role::Owner } else { Role::Member };
                Outcome::Changed
            }
            AdminOp::RevokeInvite { secret } => {
                d.invites.remove(secret);
                self.save(&mut d)?;
                return Ok(Outcome::Changed);
            }
            AdminOp::RenameUser { id, name } => {
                let n = name.trim();
                if n.is_empty() {
                    bail!("name cannot be empty");
                }
                let Some(u) = d.users.iter_mut().find(|u| &u.id == id) else {
                    bail!(Refused::new(Code::NotFound, "unknown person"))
                };
                u.name = n.to_string();
                Outcome::Changed
            }
            AdminOp::SetUserColor { id, hue } => {
                if *hue >= 360 {
                    bail!("colour out of range");
                }
                let Some(u) = d.users.iter_mut().find(|u| &u.id == id) else {
                    bail!(Refused::new(Code::NotFound, "unknown person"))
                };
                u.hue = Some(*hue);
                Outcome::Changed
            }
            AdminOp::RenameDevice { id, name } => {
                let n = name.trim();
                if n.is_empty() {
                    bail!("name cannot be empty");
                }
                let Some(x) = d.devices.iter_mut().find(|x| &x.id == id) else {
                    bail!(Refused::new(Code::NotFound, "unknown device"))
                };
                x.name = n.chars().take(40).collect();
                Outcome::Changed
            }
            AdminOp::SetRelay { relay } => {
                d.relay = relay.clone().filter(|r| !r.url.trim().is_empty());
                Outcome::Changed
            }
        };
        d.version += 1;
        self.save(&mut d)?;
        Ok(outcome)
    }

    fn check_users(&self, d: &HubData, ids: &[&String]) -> Result<()> {
        for id in ids {
            if !d.users.iter().any(|u| &u.id == *id) {
                bail!(Refused::new(Code::NotFound, "unknown person"));
            }
        }
        Ok(())
    }
}
