//! 비밀 값: Secret Service (GNOME 키링, KWallet). 세션 버스 안에서만 오가므로 평문 세션을 쓴다.

use std::collections::HashMap;
use std::time::Duration;

use x_pal::*;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::bus::{Buses, SignalRule, Target, call, on_signals, proxy};

const SERVICE: Target = Target {
    system: false,
    name: "org.freedesktop.secrets",
    path: "/org/freedesktop/secrets",
    iface: "org.freedesktop.Secret.Service",
};
const APP: &str = "dev.x.agent";
/// 키링 암호를 넣을 시간.
const UNLOCK: Duration = Duration::from_secs(120);

pub struct LinuxSecrets {
    buses: Buses,
}

/// (세션, 매개변수, 값, 형식)
type Secret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

fn attrs(key: &str) -> HashMap<&str, &str> {
    HashMap::from([("application", APP), ("key", key)])
}

impl LinuxSecrets {
    pub fn new(buses: Buses) -> Self {
        Self { buses }
    }

    fn open(&self) -> PalResult<(Connection, zbus::blocking::Proxy<'static>, OwnedObjectPath)> {
        let missing = |_| PalError::unsupported("pal.linux.no_secret_service");
        let c = self.buses.session().map_err(missing)?;
        let p = self.buses.proxy(SERVICE).map_err(missing)?;
        let (_, session): (OwnedValue, OwnedObjectPath) =
            call(&p, "OpenSession", &("plain", Value::from(""))).map_err(missing)?;
        Ok((c, p, session))
    }

    /// 묻는 창이 필요하면 띄우고 끝나기를 기다린다.
    fn prompt(&self, c: &Connection, path: &OwnedObjectPath) -> PalResult<()> {
        if path.as_str() == "/" {
            return Ok(());
        }
        const IFACE: &str = "org.freedesktop.Secret.Prompt";
        let (tx, rx) = std::sync::mpsc::channel();
        on_signals(c, &[SignalRule::new(IFACE, "Completed").at(path.as_str())], "x-secret-prompt", move |m| {
            let _ = tx.send(m.body().deserialize::<(bool, OwnedValue)>().map(|r| r.0).unwrap_or(true));
            false
        })?;
        call::<_, ()>(&proxy(c, SERVICE.name, path.as_str(), IFACE)?, "Prompt", &("",))?;
        match rx.recv_timeout(UNLOCK) {
            Ok(false) => Ok(()),
            Ok(true) => Err(PalError::Rejected { reason: x_i18n::LocalizedText::new("pal.linux.keyring_locked") }),
            Err(_) => Err(PalError::Timeout),
        }
    }

    fn unlock(&self, c: &Connection, p: &zbus::blocking::Proxy<'_>, what: &[OwnedObjectPath]) -> PalResult<()> {
        let (_, prompt): (Vec<OwnedObjectPath>, OwnedObjectPath) = call(p, "Unlock", &(what,))?;
        self.prompt(c, &prompt)
    }

    /// 이 키의 항목. 잠겨 있으면 연다.
    fn find(&self, c: &Connection, p: &zbus::blocking::Proxy<'_>, key: &str) -> PalResult<Option<OwnedObjectPath>> {
        let (open, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(p, "SearchItems", &(attrs(key),))?;
        if let Some(i) = open.into_iter().next() {
            return Ok(Some(i));
        }
        let Some(i) = locked.into_iter().next() else { return Ok(None) };
        self.unlock(c, p, std::slice::from_ref(&i))?;
        Ok(Some(i))
    }
}

impl Secrets for LinuxSecrets {
    fn get(&self, key: &str) -> PalResult<Option<Vec<u8>>> {
        let (c, p, session) = self.open()?;
        let Some(item) = self.find(&c, &p, key)? else { return Ok(None) };
        let i = proxy(&c, SERVICE.name, item.as_str(), "org.freedesktop.Secret.Item")?;
        let (s,): (Secret,) = i
            .call_method("GetSecret", &(session,))
            .map_err(crate::bus::bus_err)?
            .body()
            .deserialize()
            .map_err(crate::bus::bus_err)?;
        Ok(Some(s.2))
    }

    fn set(&self, key: &str, value: &[u8]) -> PalResult<()> {
        let (c, p, session) = self.open()?;
        let coll: OwnedObjectPath = call(&p, "ReadAlias", &("default",))?;
        if coll.as_str() == "/" {
            return Err(PalError::unsupported("pal.linux.no_keyring"));
        }
        self.unlock(&c, &p, std::slice::from_ref(&coll))?;
        let cp = proxy(&c, SERVICE.name, coll.as_str(), "org.freedesktop.Secret.Collection")?;
        let props: HashMap<&str, Value<'_>> = HashMap::from([
            ("org.freedesktop.Secret.Item.Label", format!("X: {key}").into()),
            ("org.freedesktop.Secret.Item.Attributes", attrs(key).into()),
        ]);
        let secret: Secret = (session, Vec::new(), value.to_vec(), "application/octet-stream".into());
        let (_, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&cp, "CreateItem", &(props, secret, true))?;
        self.prompt(&c, &prompt)
    }

    fn delete(&self, key: &str) -> PalResult<()> {
        let (c, p, _) = self.open()?;
        let Some(item) = self.find(&c, &p, key)? else { return Ok(()) };
        let i = proxy(&c, SERVICE.name, item.as_str(), "org.freedesktop.Secret.Item")?;
        let prompt: OwnedObjectPath = call(&i, "Delete", &())?;
        self.prompt(&c, &prompt)
    }
}
