//! `input_devices` 접근 (specs/07 §8.8, FR-INP-012).

use rusqlite::params;
use x_core::input_store::{DeviceRecord, InputDeviceStore};

use crate::StateDb;

impl InputDeviceStore for StateDb {
    fn devices(&self) -> Vec<DeviceRecord> {
        let conn = self.conn.lock();
        let read = || -> rusqlite::Result<Vec<DeviceRecord>> {
            conn.prepare("SELECT key, name, class, alias, last_seen FROM input_devices ORDER BY key")?
                .query_map([], |r| {
                    Ok(DeviceRecord {
                        key: r.get(0)?,
                        name: r.get(1)?,
                        class: r.get(2)?,
                        alias: r.get(3)?,
                        last_seen: r.get(4)?,
                    })
                })?
                .collect()
        };
        read().unwrap_or_else(|e| {
            tracing::warn!(error = %e, "입력 장치 목록을 읽지 못함");
            Vec::new()
        })
    }

    fn device_seen(&self, d: &DeviceRecord) -> Result<(), String> {
        self.conn
            .lock()
            .execute(
                "INSERT INTO input_devices (key, name, class, alias, last_seen) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (key) DO UPDATE SET name = ?2, class = ?3, last_seen = ?5",
                params![d.key, d.name, d.class, d.alias, d.last_seen],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }

    fn set_device_alias(&self, key: &str, alias: Option<&str>) -> Result<bool, String> {
        self.conn
            .lock()
            .execute("UPDATE input_devices SET alias = ?2 WHERE key = ?1", params![key, alias])
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    }

    fn forget_device(&self, key: &str) -> Result<bool, String> {
        self.conn
            .lock()
            .execute("DELETE FROM input_devices WHERE key = ?1", params![key])
            .map(|n| n > 0)
            .map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 별칭은 장치를 다시 봐도 남고, 지우면 사라진다. 재시작을 넘어 유지된다.
    #[test]
    fn fr_inp_012_device_alias_survives_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let mut d = DeviceRecord {
            key: "046d:c52b".into(),
            name: "Mouse".into(),
            class: "mouse".into(),
            alias: None,
            last_seen: 1,
        };
        {
            let db = StateDb::open(&path).unwrap();
            db.device_seen(&d).unwrap();
            assert!(db.set_device_alias(&d.key, Some("사무실")).unwrap());
            assert!(!db.set_device_alias("0000:0000", Some("x")).unwrap());
        }
        let db = StateDb::open(&path).unwrap();
        d.name = "Mouse 2".into();
        d.last_seen = 9;
        db.device_seen(&d).unwrap();
        let got = db.devices();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].name.as_str(), got[0].last_seen), ("Mouse 2", 9));
        assert_eq!(got[0].alias.as_deref(), Some("사무실"));
        assert!(db.forget_device(&d.key).unwrap());
        assert!(db.devices().is_empty() && !db.forget_device(&d.key).unwrap());
    }
}
