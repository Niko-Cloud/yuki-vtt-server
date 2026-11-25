//! What the window needs before the wifi opens: which network it opened on last time, the
//! networks the DM said are home (no safety notice there again), and what this computer's
//! firewall will do about phones.

use super::Network;
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Kept in the data folder between runs. A network is its adapter plus its address range, not
/// its wifi name, which every system hides differently.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    /// The network the wifi table opened on last.
    pub last: Option<String>,
    /// Networks the DM ticked "I'm at home, don't ask again" on.
    #[serde(default)]
    pub home: Vec<String>,
}

fn key(network: &Network) -> String {
    format!("{} {}", network.adapter, network.range)
}

impl Settings {
    pub fn load(data: &Path) -> Self {
        std::fs::read_to_string(data.join("wifi.json"))
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, data: &Path) -> std::io::Result<()> {
        std::fs::write(
            data.join("wifi.json"),
            serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?,
        )
    }

    /// The network to open on without asking: the only one, or the one used last time when
    /// it's still here. None when the DM has to pick.
    pub fn pick<'a>(&self, networks: &'a [Network]) -> Option<&'a Network> {
        if let [only] = networks {
            return Some(only);
        }
        let last = self.last.as_deref()?;
        networks.iter().find(|n| key(n) == last)
    }

    /// Whether the safety notice shows before opening on this network.
    pub fn asks_on(&self, network: &Network) -> bool {
        !self.home.contains(&key(network))
    }

    pub fn opened_on(&mut self, network: &Network, at_home: bool) {
        self.last = Some(key(network));
        if at_home && self.asks_on(network) {
            self.home.push(key(network));
        }
    }
}

/// What the computer's firewall will do about phones, for the window to say before it asks.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum Firewall {
    /// Nothing known to be in the way.
    None,
    /// A Linux firewall is on: commands to let the network in (with sudo, and with pkexec for
    /// anyone without a terminal at hand).
    Linux { name: String, commands: Vec<String> },
    /// Windows asks the first time; on a network it calls Public, phones can't join at all.
    Windows { public: bool },
    /// macOS may ask to allow incoming connections.
    Mac,
}

/// Asks the system whether a service is running. Tests answer for it.
pub trait Services {
    fn running(&self, service: &str) -> bool;
}

/// The real system's services, by `systemctl is-active` (no root needed).
pub struct Systemctl;

impl Services for Systemctl {
    fn running(&self, service: &str) -> bool {
        std::process::Command::new("systemctl")
            .args(["is-active", "--quiet", service])
            .status()
            .is_ok_and(|status| status.success())
    }
}

/// Linux: which firewall is on, and the one command that lets this network's phones in.
pub fn linux_firewall(network: &Network, services: &dyn Services, port: u16) -> Firewall {
    let both = |command: String| vec![format!("sudo {command}"), format!("pkexec {command}")];
    if services.running("ufw") {
        return Firewall::Linux {
            name: "ufw".into(),
            commands: both(format!(
                "ufw allow from {} to any port {port} proto tcp",
                network.range
            )),
        };
    }
    if services.running("firewalld") {
        return Firewall::Linux {
            name: "firewalld".into(),
            commands: vec![
                format!(
                    "sudo firewall-cmd --permanent --add-port={port}/tcp && sudo firewall-cmd --reload"
                ),
                format!(
                    "pkexec sh -c 'firewall-cmd --permanent --add-port={port}/tcp && firewall-cmd --reload'"
                ),
            ],
        };
    }
    Firewall::None
}

/// This computer's firewall, as it stands for a network.
pub fn firewall(network: &Network, port: u16) -> Firewall {
    if cfg!(target_os = "linux") {
        linux_firewall(network, &Systemctl, port)
    } else if cfg!(windows) {
        Firewall::Windows {
            public: windows_public(network),
        }
    } else if cfg!(target_os = "macos") {
        Firewall::Mac
    } else {
        Firewall::None
    }
}

// Whether Windows calls this network Public (then its firewall keeps phones out): asked of
// PowerShell, which reads the same setting as Settings > Network.
#[cfg(windows)]
fn windows_public(network: &Network) -> bool {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000;
    let script = format!(
        "(Get-NetConnectionProfile | Where-Object {{ (Get-NetIPAddress -InterfaceIndex $_.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue).IPAddress -eq '{}' }}).NetworkCategory",
        network.address
    );
    std::process::Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .creation_flags(NO_WINDOW)
        .output()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim() == "Public")
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn windows_public(_: &Network) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn network(adapter: &str, range: &str) -> Network {
        Network {
            adapter: adapter.into(),
            label: "Wifi".into(),
            wireless: true,
            address: Ipv4Addr::new(192, 168, 1, 150),
            range: range.into(),
        }
    }

    struct Running(&'static [&'static str]);

    impl Services for Running {
        fn running(&self, service: &str) -> bool {
            self.0.contains(&service)
        }
    }

    #[test]
    fn opens_on_the_only_network_or_the_last_one_and_asks_otherwise() {
        let wifi = network("wlan0", "192.168.1.0/24");
        let cable = network("enp3s0", "192.168.1.0/24");
        let mut settings = Settings::default();
        assert_eq!(settings.pick(std::slice::from_ref(&wifi)), Some(&wifi));
        let both = [wifi.clone(), cable.clone()];
        assert_eq!(settings.pick(&both), None);
        settings.opened_on(&cable, false);
        assert_eq!(settings.pick(&both), Some(&cable));
        // The same adapter on another network is another network.
        let elsewhere = [network("enp3s0", "10.0.0.0/24"), wifi.clone()];
        assert_eq!(settings.pick(&elsewhere), None);
    }

    #[test]
    fn asks_on_every_network_but_the_ones_called_home() {
        let mut settings = Settings::default();
        let home = network("wlan0", "192.168.1.0/24");
        let cafe = network("wlan0", "10.20.0.0/16");
        assert!(settings.asks_on(&home));
        settings.opened_on(&home, true);
        settings.opened_on(&home, true);
        assert!(!settings.asks_on(&home));
        assert_eq!(settings.home.len(), 1);
        assert!(settings.asks_on(&cafe));
        settings.opened_on(&cafe, false);
        assert!(settings.asks_on(&cafe));
    }

    #[test]
    fn says_how_to_let_phones_through_a_linux_firewall() {
        let home = network("wlan0", "192.168.1.0/24");
        assert_eq!(
            linux_firewall(&home, &Running(&["ufw"]), 4611),
            Firewall::Linux {
                name: "ufw".into(),
                commands: vec![
                    "sudo ufw allow from 192.168.1.0/24 to any port 4611 proto tcp".into(),
                    "pkexec ufw allow from 192.168.1.0/24 to any port 4611 proto tcp".into(),
                ],
            }
        );
        let Firewall::Linux { name, commands } =
            linux_firewall(&home, &Running(&["firewalld"]), 4611)
        else {
            panic!("firewalld should be found");
        };
        assert_eq!(name, "firewalld");
        assert!(commands[0].contains("--add-port=4611/tcp"));
        assert_eq!(linux_firewall(&home, &Running(&[]), 4611), Firewall::None);
    }
}
