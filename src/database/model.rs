//! The app's database state, shared by every window (a `Global`): the saved
//! connections, the live ones, and what's been read of their catalogs. The
//! Database view draws it and the workspace runs statements through it.

use std::{collections::HashMap, sync::Arc};

use gpui::{App, AppContext, Context, Entity, Global, Task};

use super::{ColumnInfo, ConnectionConfig, DbKind, DbObject, SshAuth, Subprogram, backend::Session};

pub enum Live {
    Connecting,
    Connected(Arc<Session>),
    Failed(String),
}

#[derive(Clone)]
pub enum Loaded<T> {
    Loading,
    Ready(T),
    Failed(String),
}

/// What's listed under an object: a table's columns, a package's subprograms.
#[derive(Clone)]
pub enum Details {
    Columns(Vec<ColumnInfo>),
    Subprograms(Vec<Subprogram>),
}

/// (connection, owner)
pub type SchemaKey = (String, String);
/// (connection, owner, object name)
pub type ObjectKey = (String, String, String);

pub struct DbModel {
    pub connections: Vec<ConnectionConfig>,
    pub live: HashMap<String, Live>,
    pub schemas: HashMap<String, Loaded<Vec<String>>>,
    pub objects: HashMap<SchemaKey, Loaded<Vec<DbObject>>>,
    pub details: HashMap<ObjectKey, Loaded<Details>>,
}

struct GlobalModel(Entity<DbModel>);

impl Global for GlobalModel {}

impl DbModel {
    pub fn global(cx: &mut App) -> Entity<DbModel> {
        if let Some(model) = cx.try_global::<GlobalModel>() {
            return model.0.clone();
        }
        let model = cx.new(|_| DbModel {
            connections: super::load_connections(),
            live: HashMap::new(),
            schemas: HashMap::new(),
            objects: HashMap::new(),
            details: HashMap::new(),
        });
        cx.set_global(GlobalModel(model.clone()));
        model
    }

    pub fn config(&self, id: &str) -> Option<&ConnectionConfig> {
        self.connections.iter().find(|c| c.id == id)
    }

    pub fn session(&self, id: &str) -> Option<Arc<Session>> {
        match self.live.get(id) {
            Some(Live::Connected(session)) => Some(session.clone()),
            _ => None,
        }
    }

    pub fn is_connected(&self, id: &str) -> bool {
        matches!(self.live.get(id), Some(Live::Connected(_)))
    }

    /// The connected ones, in the list's order.
    pub fn connected(&self) -> Vec<&ConnectionConfig> {
        self.connections.iter().filter(|c| self.is_connected(&c.id)).collect()
    }

    /// Adds or replaces a connection, saving the list (and its password and
    /// SSH secret, when they're to be kept). A changed connection disconnects.
    /// The task says whether all were saved.
    pub fn save(&mut self, config: ConnectionConfig, password: Option<String>, ssh_secret: Option<String>, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let keychain = match (password, config.save_password) {
            (Some(password), true) => write_password(&config.id, Some(password), cx),
            (_, false) => write_password(&config.id, None, cx),
            _ => Task::ready(Ok(())),
        };
        let ssh_keychain = match (&config.ssh, ssh_secret.filter(|s| !s.is_empty())) {
            (Some(ssh), secret) if ssh.save_secret && config.kind != DbKind::Sqlite => match secret {
                Some(secret) => write_ssh_secret(&config.id, Some(secret), cx),
                None => Task::ready(Ok(())),
            },
            _ => write_ssh_secret(&config.id, None, cx),
        };
        match self.connections.iter().position(|c| c.id == config.id) {
            Some(ix) => {
                if self.connections[ix] != config {
                    self.forget(&config.id);
                }
                self.connections[ix] = config;
            }
            None => self.connections.push(config),
        }
        let saved = super::save_connections(&self.connections).map_err(|e| format!("Couldn't save the connections: {e}"));
        cx.notify();
        both(vec![keychain, ssh_keychain], saved, cx)
    }

    /// The password prompt's Save password: keeps `password` in the keychain
    /// (None: forgets the saved one), without disconnecting.
    pub fn keep_password(&mut self, id: &str, password: Option<&str>, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if !self.connections.iter().any(|c| c.id == id) {
            return Task::ready(Ok(()));
        }
        let keychain = write_password(id, password.map(str::to_string), cx);
        if let Some(config) = self.connections.iter_mut().find(|c| c.id == id) {
            config.save_password = password.is_some();
        }
        let saved = super::save_connections(&self.connections).map_err(|e| format!("Couldn't save the connections: {e}"));
        cx.notify();
        both(vec![keychain], saved, cx)
    }

    /// The SSH password prompt's Save SSH password: keeps `secret` in the
    /// keychain (None: forgets it), without disconnecting.
    pub fn keep_ssh_secret(&mut self, id: &str, secret: Option<&str>, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        if !self.connections.iter().any(|c| c.id == id) {
            return Task::ready(Ok(()));
        }
        let keychain = write_ssh_secret(id, secret.map(str::to_string), cx);
        if let Some(config) = self.connections.iter_mut().find(|c| c.id == id)
            && let Some(ssh) = config.ssh.as_mut()
        {
            ssh.save_secret = secret.is_some();
        }
        let saved = super::save_connections(&self.connections).map_err(|e| format!("Couldn't save the connections: {e}"));
        cx.notify();
        both(vec![keychain], saved, cx)
    }

    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        self.forget(id);
        self.connections.retain(|c| c.id != id);
        let keychain = write_password(id, None, cx);
        let ssh_keychain = write_ssh_secret(id, None, cx);
        let saved = super::save_connections(&self.connections).map_err(|e| format!("Couldn't save the connections: {e}"));
        cx.notify();
        both(vec![keychain, ssh_keychain], saved, cx)
    }

    /// Drops a connection's session and everything read through it.
    fn forget(&mut self, id: &str) {
        self.live.remove(id);
        self.schemas.remove(id);
        self.objects.retain(|(c, _), _| c != id);
        self.details.retain(|(c, _, _), _| c != id);
    }

    pub fn disconnect(&mut self, id: &str, cx: &mut Context<Self>) {
        self.forget(id);
        cx.notify();
    }

    /// Reads everything again (after the user changed things elsewhere).
    pub fn refresh(&mut self, id: &str, cx: &mut Context<Self>) {
        self.schemas.remove(id);
        self.objects.retain(|(c, _), _| c != id);
        self.details.retain(|(c, _, _), _| c != id);
        cx.notify();
    }

    /// Reads one schema's objects again (after compiling one of them).
    pub fn refresh_schema(&mut self, id: &str, owner: &str, cx: &mut Context<Self>) {
        if self.objects.contains_key(&(id.to_string(), owner.to_string())) {
            self.objects.remove(&(id.to_string(), owner.to_string()));
            self.load_objects(id, owner, cx);
        }
    }

    /// Connects with `password` and `ssh_secret`, else the saved ones.
    /// Resolves with an error to show (also kept in `live` as `Failed`).
    pub fn connect(&mut self, id: &str, password: Option<String>, ssh_secret: Option<String>, cx: &mut Context<Self>) -> Task<Result<(), String>> {
        let Some(config) = self.config(id).cloned() else { return Task::ready(Err("No such connection".into())) };
        // The saved one is read in the background: the keychain can wait
        // for the user to allow Kuana in. A SQLite file has none.
        let password = match password {
            Some(password) => Task::ready(Some(password)),
            None if !config.kind.has_login() => Task::ready(Some(String::new())),
            None if config.save_password => {
                let id = id.to_string();
                cx.background_executor().spawn(async move { super::saved_password(&id) })
            }
            None => return Task::ready(Err(NEEDS_PASSWORD.into())),
        };
        let tunnel = config.ssh.as_ref().filter(|_| config.kind != DbKind::Sqlite);
        let ssh_required = tunnel.is_some_and(|ssh| matches!(ssh.auth, SshAuth::Password));
        let ssh = match tunnel {
            None => Task::ready(None),
            Some(ssh) => {
                if let Some(secret) = ssh_secret.filter(|s| !s.is_empty()) {
                    super::note_ssh_secret(id, Some(secret.clone()));
                    Task::ready(Some(secret))
                } else if ssh.save_secret {
                    let id = id.to_string();
                    cx.background_executor().spawn(async move { super::saved_ssh_secret(&id) })
                } else {
                    let cached = super::cached_ssh_secret(id).flatten().filter(|s| !s.is_empty());
                    if ssh_required && cached.is_none() {
                        return Task::ready(Err(NEEDS_SSH_PASSWORD.into()));
                    }
                    Task::ready(cached)
                }
            }
        };
        self.live.insert(id.to_string(), Live::Connecting);
        cx.notify();
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let Some(password) = password.await else {
                this.update(cx, |this, cx| {
                    if matches!(this.live.get(&id), Some(Live::Connecting)) {
                        this.live.remove(&id);
                        cx.notify();
                    }
                })
                .ok();
                return Err(NEEDS_PASSWORD.into());
            };
            let ssh_secret = ssh.await.filter(|s| !s.is_empty());
            if ssh_required && ssh_secret.is_none() {
                this.update(cx, |this, cx| {
                    if matches!(this.live.get(&id), Some(Live::Connecting)) {
                        this.live.remove(&id);
                        cx.notify();
                    }
                })
                .ok();
                return Err(NEEDS_SSH_PASSWORD.into());
            }
            let connecting = Session::connect(&config, password, ssh_secret);
            let result = connecting.await.unwrap_or_else(|_| Err("The connection thread stopped".into()));
            this.update(cx, |this, cx| {
                // Disconnected (or removed) meanwhile.
                if !matches!(this.live.get(&id), Some(Live::Connecting)) {
                    return Err("Cancelled".to_string());
                }
                let out = match result {
                    Ok(session) => {
                        this.live.insert(id.clone(), Live::Connected(Arc::new(session)));
                        Ok(())
                    }
                    Err(err) => {
                        this.live.insert(id.clone(), Live::Failed(err.clone()));
                        Err(err)
                    }
                };
                cx.notify();
                out
            })
            .unwrap_or_else(|_| Err("Closed".into()))
        })
    }

    pub fn load_schemas(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.schemas.contains_key(id) {
            return;
        }
        let Some(session) = self.session(id) else { return };
        self.schemas.insert(id.to_string(), Loaded::Loading);
        let job = session.run(|db| db.schemas());
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.is_connected(&id) {
                    this.schemas.insert(id, loaded(result));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn load_objects(&mut self, id: &str, owner: &str, cx: &mut Context<Self>) {
        let key = (id.to_string(), owner.to_string());
        if self.objects.contains_key(&key) {
            return;
        }
        let Some(session) = self.session(id) else { return };
        self.objects.insert(key.clone(), Loaded::Loading);
        let owner = owner.to_string();
        let job = session.run(move |db| db.objects(&owner));
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.is_connected(&key.0) {
                    this.objects.insert(key, loaded(result));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// A table's columns or a package's subprograms.
    pub fn load_details(&mut self, id: &str, owner: &str, object: &DbObject, cx: &mut Context<Self>) {
        let key = (id.to_string(), owner.to_string(), object.name.clone());
        if self.details.contains_key(&key) {
            return;
        }
        let Some(session) = self.session(id) else { return };
        self.details.insert(key.clone(), Loaded::Loading);
        let (owner, name, columns) = (owner.to_string(), object.name.clone(), object.kind.has_columns());
        let job = session.run(move |db| if columns { db.columns(&owner, &name).map(Details::Columns) } else { db.subprograms(&owner, &name).map(Details::Subprograms) });
        cx.spawn(async move |this, cx| {
            let result = job.await;
            this.update(cx, |this, cx| {
                if this.is_connected(&key.0) {
                    this.details.insert(key, loaded(result));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
}

/// Notes `id`'s password (None: none) and writes it to the keychain in
/// the background.
fn write_password(id: &str, password: Option<String>, cx: &mut Context<DbModel>) -> Task<Result<(), String>> {
    super::note_password(id, password.clone());
    let id = id.to_string();
    cx.background_executor().spawn(async move {
        match password {
            Some(password) => super::save_password(&id, &password).map_err(|e| format!("Couldn't save the password: {e}")),
            None => {
                super::forget_password(&id);
                Ok(())
            }
        }
    })
}

/// Notes `id`'s SSH secret (None: none) and writes it to the keychain in the
/// background.
fn write_ssh_secret(id: &str, secret: Option<String>, cx: &mut Context<DbModel>) -> Task<Result<(), String>> {
    super::note_ssh_secret(id, secret.clone());
    let id = id.to_string();
    cx.background_executor().spawn(async move {
        match secret {
            Some(secret) => super::save_ssh_secret(&id, &secret).map_err(|e| format!("Couldn't save the SSH password: {e}")),
            None => {
                super::forget_ssh_secret(&id);
                Ok(())
            }
        }
    })
}

/// The keychain writes, then the connection list's result.
fn both(keychain: Vec<Task<Result<(), String>>>, saved: Result<(), String>, cx: &mut Context<DbModel>) -> Task<Result<(), String>> {
    cx.background_executor().spawn(async move {
        for task in keychain {
            task.await?;
        }
        saved
    })
}

pub const NEEDS_PASSWORD: &str = "Enter the password to connect";
/// `connect`'s error when the SSH tunnel needs a password and none is saved.
pub const NEEDS_SSH_PASSWORD: &str = "Enter the SSH password to connect";

fn loaded<T>(result: Result<T, String>) -> Loaded<T> {
    match result {
        Ok(value) => Loaded::Ready(value),
        Err(err) => Loaded::Failed(err),
    }
}
