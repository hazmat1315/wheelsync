//! DNS-SD announcement of `_wheelsync._tcp.local.`
//!
//! TXT records (all ASCII strings):
//! * `pv`   — protocol version (e.g. "1")
//! * `pmin` — oldest protocol version accepted
//! * `app`  — desktop app version
//! * `name` — device name (UTF-8, also the instance name)
//! * `id`   — server UUID, 32 lowercase hex chars

use crate::LinkConfig;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use wheelsync_core::{APP_VERSION, MDNS_SERVICE_TYPE, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};

pub struct Announcer {
    daemon: ServiceDaemon,
    fullname: String,
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

impl Announcer {
    pub fn start(cfg: &LinkConfig, port: u16) -> Result<Announcer, mdns_sd::Error> {
        let daemon = ServiceDaemon::new()?;
        let id = hex(&cfg.server_id);
        let host = format!("wheelsync-{}.local.", &id[..8]);
        let props = [
            ("pv", PROTOCOL_VERSION.to_string()),
            ("pmin", MIN_PROTOCOL_VERSION.to_string()),
            ("app", APP_VERSION.to_string()),
            ("name", cfg.server_name.clone()),
            ("id", id),
        ];
        let info = ServiceInfo::new(
            MDNS_SERVICE_TYPE,
            &cfg.server_name,
            &host,
            (),
            port,
            &props[..],
        )?
        .enable_addr_auto();
        let fullname = info.get_fullname().to_owned();
        daemon.register(info)?;
        tracing::info!("mDNS: announced {fullname} on port {port}");
        Ok(Announcer { daemon, fullname })
    }
}

impl Drop for Announcer {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
        let _ = self.daemon.shutdown();
    }
}
