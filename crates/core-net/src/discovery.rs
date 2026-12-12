use anyhow::{ensure, Result};
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use std::{collections::BTreeSet, net::SocketAddr, time::Duration};
use tokio::time::{timeout_at, Instant};

pub const SERVICE: &str = "_p2pviewer._udp.local.";

pub struct Discovery(ServiceDaemon);
impl Discovery {
    pub fn new() -> Result<Self> {
        Ok(Self(ServiceDaemon::new()?))
    }
    pub fn advertise(&self, name: &str, port: u16) -> Result<()> {
        ensure!(
            !name.is_empty()
                && name.len() <= 63
                && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "use a simple DNS label"
        );
        let info = ServiceInfo::new(SERVICE, name, &format!("{name}.local."), "", port, None)?
            .enable_addr_auto();
        self.0.register(info)?;
        Ok(())
    }
    pub async fn browse(&self, wait: Duration) -> Result<Vec<(String, SocketAddr)>> {
        let events = self.0.browse(SERVICE)?;
        let mut deadline = Instant::now() + wait;
        let mut hosts = BTreeSet::new();
        while let Ok(event) = timeout_at(deadline, events.recv_async()).await {
            if let ServiceEvent::ServiceResolved(info) = event? {
                for ip in info.get_addresses().iter().filter(|i| i.is_ipv4()) {
                    if hosts.is_empty() {
                        deadline = deadline.min(Instant::now() + Duration::from_millis(900))
                    }
                    hosts.insert((
                        info.get_fullname().to_owned(),
                        SocketAddr::new(*ip, info.get_port()),
                    ));
                }
            }
        }
        self.0.stop_browse(SERVICE)?;
        Ok(hosts.into_iter().collect())
    }
}
impl Drop for Discovery {
    fn drop(&mut self) {
        let _ = self.0.shutdown();
    }
}
