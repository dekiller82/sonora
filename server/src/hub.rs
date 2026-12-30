//! Live link between the devices of one user: who is online, what each plays, and remote control.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::sync::mpsc::Sender;

#[derive(Clone, Serialize, Deserialize)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub kind: String,
}

struct Conn {
    user: i64,
    device: Device,
    state: Value,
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
        self.conns.lock().unwrap().insert(key, Conn { user, device, state: Value::Null, tx });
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
            c.user
        };
        self.announce(user);
    }

    /// Passes a command to another device of the same user.
    pub fn command(&self, from: u64, to: &str, command: Value) {
        let conns = self.conns.lock().unwrap();
        let Some(me) = conns.get(&from) else { return };
        let msg = json!({"type": "command", "from": me.device.id, "command": command}).to_string();
        for c in conns.values().filter(|c| c.user == me.user && c.device.id == to) {
            let _ = c.tx.try_send(msg.clone());
        }
    }

    fn announce(&self, user: i64) {
        let conns = self.conns.lock().unwrap();
        let mine: Vec<_> = conns.values().filter(|c| c.user == user).collect();
        let list: Vec<_> = mine
            .iter()
            .map(|c| json!({"id": c.device.id, "name": c.device.name, "kind": c.device.kind, "state": c.state}))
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

    pub fn playing(&self) -> bool {
        self.conns.lock().unwrap().values().any(|c| c.state["playing"] == true)
    }

    pub fn online(&self) -> usize {
        self.conns.lock().unwrap().len()
    }
}
