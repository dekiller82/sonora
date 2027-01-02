//! Live link between the devices of one user: who is online, what each plays, and remote control.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;
use tokio::sync::mpsc::Sender;

#[derive(Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String,
    /// The app knows about listening together.
    #[serde(default)]
    pub together: bool,
}

struct Conn {
    user: i64,
    device: Device,
    state: Value,
    /// When the state came.
    since: Instant,
    tx: Sender<String>,
}

#[derive(Default)]
pub struct Hub {
    next: AtomicU64,
    conns: Mutex<HashMap<u64, Conn>>,
}

impl Hub {
    pub fn join(&self, user: i64, device: Device, tx: Sender<String>) -> u64 {
        let key = self.next.fetch_add(1, Ordering::Relaxed);
        self.conns.lock().unwrap().insert(key, Conn { user, device, state: Value::Null, since: Instant::now(), tx });
        self.announce(user);
        key
    }

    pub fn leave(&self, key: u64) {
        let gone = self.conns.lock().unwrap().remove(&key);
        if let Some(c) = gone {
            self.announce(c.user);
        }
    }

    pub fn set_state(&self, key: u64, state: Value) {
        let user = {
            let mut conns = self.conns.lock().unwrap();
            let Some(c) = conns.get_mut(&key) else { return };
            c.state = state;
            c.since = Instant::now();
            c.user
        };
        self.announce(user);
    }

    /// Passes a command to another device of the same user.
    pub fn command(&self, from: u64, to: &str, command: Value) {
        let conns = self.conns.lock().unwrap();
        let Some(me) = conns.get(&from) else { return };
        let msg = json!({"type": "command", "from": me.device.id, "command": command}).to_string();
        if let Some((_, c)) = conns.iter().filter(|(_, c)| c.user == me.user && c.device.id == to).max_by_key(|(k, _)| **k) {
            let _ = c.tx.try_send(msg);
        }
    }

    fn announce(&self, user: i64) {
        let conns = self.conns.lock().unwrap();
        let mine: Vec<_> = conns.values().filter(|c| c.user == user).collect();
        // A device that lost its connection and came back is there twice for a while. Only the new one counts.
        let newest = |k: &u64, c: &Conn| !conns.iter().any(|(j, d)| j > k && d.user == user && d.device.id == c.device.id);
        let list: Vec<_> = conns
            .iter()
            .filter(|(k, c)| c.user == user && newest(k, c))
            .map(|(_, c)| json!({"id": c.device.id, "name": c.device.name, "kind": c.device.kind, "state": c.state, "ageMs": c.since.elapsed().as_millis() as u64}))
            .collect();
        let msg = json!({"type": "devices", "devices": list}).to_string();
        for c in mine {
            let _ = c.tx.try_send(msg.clone());
        }
    }

    pub fn library_changed(&self) {
        for c in self.conns.lock().unwrap().values() {
            let _ = c.tx.try_send(json!({"type": "library"}).to_string());
        }
    }

    /// Something of one user changed, such as the shows they follow.
    pub fn user_changed(&self, user: i64) {
        for c in self.conns.lock().unwrap().values().filter(|c| c.user == user) {
            let _ = c.tx.try_send(json!({"type": "library"}).to_string());
        }
    }

    /// Closes the live links of a user whose access changed.
    pub fn drop_user(&self, user: i64) {
        self.conns.lock().unwrap().retain(|_, c| c.user != user);
    }

    /// The person and device behind a connection.
    pub fn who(&self, key: u64) -> Option<(i64, String)> {
        self.conns.lock().unwrap().get(&key).map(|c| (c.user, c.device.id.clone()))
    }

    pub fn has(&self, user: i64, device: &str) -> bool {
        self.conns.lock().unwrap().values().any(|c| c.user == user && c.device.id == device)
    }

    /// The devices of a person whose app knows about listening together.
    pub fn devices_of(&self, user: i64) -> impl Iterator<Item = String> + use<> {
        let all: HashSet<_> = self.conns.lock().unwrap().values().filter(|c| c.user == user && c.device.together).map(|c| c.device.id.clone()).collect();
        all.into_iter()
    }

    /// Sends a message to one device.
    pub fn tell(&self, user: i64, device: &str, v: &Value) {
        let conns = self.conns.lock().unwrap();
        if let Some((_, c)) = conns.iter().filter(|(_, c)| c.user == user && c.device.id == device && c.device.together).max_by_key(|(k, _)| **k) {
            let _ = c.tx.try_send(v.to_string());
        }
    }

    pub fn playing(&self) -> bool {
        self.conns.lock().unwrap().values().any(|c| c.state["playing"] == true)
    }

    pub fn online(&self) -> usize {
        self.conns.lock().unwrap().len()
    }
}
