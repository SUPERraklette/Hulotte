//! The diagnostic: is this machine ready for LocalSend and AirDrop?
//!
//! Every check is quick and needs no privileges; it may run commands such as
//! `firewall-cmd --query-port`, so call [`run`] off the UI thread. A check
//! that fails can carry a [`Fix`]: a command to run (firewalld asks polkit
//! for the password itself) or one to copy.

use std::fmt::Write as _;
use std::net::{Ipv4Addr, TcpListener, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Where owly is installed, when it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwlyInstall {
    /// owlyd's D-Bus activation file: what Hulotte needs.
    pub service: PathBuf,
    /// The `owly` command, for `owly doctor` and the like.
    pub cli: Option<PathBuf>,
    pub version: Option<String>,
}

impl OwlyInstall {
    /// "owly 0.5.0 (/usr/bin/owly)", for the Preferences.
    pub fn describe(&self) -> String {
        let version = self.version.as_deref().unwrap_or("owly");
        match &self.cli {
            Some(cli) => format!("{version} ({})", cli.display()),
            None => format!("{version} (service {})", self.service.display()),
        }
    }
}

/// Looks for owly: its D-Bus service (packages, NixOS, /usr/local), and
/// its command in PATH.
pub fn detect_owly() -> Option<OwlyInstall> {
    const NAME: &str = "io.github.t4t5.Owly.service";
    let service = [
        "/usr/share/dbus-1/system-services",
        "/usr/local/share/dbus-1/system-services",
        "/run/current-system/sw/share/dbus-1/system-services",
    ]
    .iter()
    .map(|dir| Path::new(dir).join(NAME))
    .find(|path| path.exists())?;
    let cli = std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|dir| dir.join("owly"))
            .find(|path| path.is_file())
    });
    let version = cli.as_ref().and_then(|cli| {
        output(&cli.to_string_lossy(), &["--version"]).map(|v| v.trim().to_string())
    });
    Some(OwlyInstall {
        service,
        cli,
        version: version.filter(|v| !v.is_empty()),
    })
}

/// LocalSend's multicast group.
const LOCALSEND_GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    Network,
    Firewall,
    LocalSend,
    AirDrop,
}

impl Section {
    pub fn title(self) -> &'static str {
        match self {
            Section::Network => "Réseau",
            Section::Firewall => "Pare-feu",
            Section::LocalSend => "LocalSend",
            Section::AirDrop => "AirDrop",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Ok,
    Info,
    Warning,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Fix {
    /// Run this; the command asks for a password itself if it needs one.
    Run { label: String, argv: Vec<String> },
    /// The user has to run this in a terminal.
    Copy { label: String, text: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub section: Section,
    pub title: String,
    pub status: Status,
    pub detail: String,
    pub fix: Option<Fix>,
}

impl Check {
    fn new(section: Section, title: &str, status: Status, detail: impl Into<String>) -> Self {
        Check {
            section,
            title: title.into(),
            status,
            detail: detail.into(),
            fix: None,
        }
    }

    fn with_fix(mut self, fix: Fix) -> Self {
        self.fix = Some(fix);
        self
    }
}

/// What the diagnostic needs to know about Hulotte itself.
#[derive(Debug, Clone)]
pub struct Input {
    pub localsend_enabled: bool,
    pub localsend_port: u16,
    /// Hulotte's own LocalSend server is up: the port is in use by us.
    pub localsend_listening: bool,
    pub download_dir: PathBuf,
    pub identity_dir: PathBuf,
    pub airdrop_enabled: bool,
    pub airdrop_simulation: bool,
}

/// Runs every check, in display order.
pub fn run(input: &Input) -> Vec<Check> {
    let interfaces = interfaces();
    let mut checks = Vec::new();
    network(&interfaces, &mut checks);
    firewall(input, &mut checks);
    localsend(input, &interfaces, &mut checks);
    airdrop(input, &interfaces, &mut checks);
    checks
}

/// The checks as plain text, to paste in a bug report.
pub fn report(checks: &[Check]) -> String {
    let mut text = format!("Diagnostic Hulotte {}\n", env!("CARGO_PKG_VERSION"));
    let mut section = None;
    for check in checks {
        if section != Some(check.section) {
            section = Some(check.section);
            let _ = write!(text, "\n## {}\n", check.section.title());
        }
        let mark = match check.status {
            Status::Ok => "OK  ",
            Status::Info => "INFO",
            Status::Warning => "ATTN",
            Status::Error => "ERR ",
        };
        let _ = writeln!(text, "[{mark}] {} : {}", check.title, check.detail);
    }
    text
}

/// A network interface that is up, with its IPv4 address if it has one.
#[derive(Debug, Clone)]
struct Interface {
    name: String,
    ipv4: Vec<Ipv4Addr>,
    wireless: bool,
    driver: Option<String>,
}

fn interfaces() -> Vec<Interface> {
    let mut by_name: Vec<Interface> = Vec::new();
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return by_name;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let dir = entry.path();
        if name == "lo" || !dir.join("device").exists() {
            continue; // Loopback, bridges, VPNs, containers.
        }
        let up = std::fs::read_to_string(dir.join("operstate"))
            .map(|s| s.trim() == "up")
            .unwrap_or(false);
        if !up {
            continue;
        }
        let driver = std::fs::read_link(dir.join("device/driver"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
        by_name.push(Interface {
            ipv4: Vec::new(),
            wireless: dir.join("wireless").exists() || dir.join("phy80211").exists(),
            driver,
            name,
        });
    }
    // Addresses: `ip -4 -o addr` is on every distribution.
    if let Some(out) = output("ip", &["-4", "-o", "addr", "show"]) {
        for line in out.lines() {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if let (Some(name), Some(pos)) =
                (fields.get(1), fields.iter().position(|f| *f == "inet"))
                && let Some(addr) = fields.get(pos + 1).and_then(|a| a.split('/').next())
                && let Ok(ip) = addr.parse::<Ipv4Addr>()
                && let Some(iface) = by_name.iter_mut().find(|i| i.name == *name)
            {
                iface.ipv4.push(ip);
            }
        }
    }
    by_name.sort_by(|a, b| a.name.cmp(&b.name));
    by_name
}

/// Runs a command, returning its standard output when it succeeds.
fn output(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs a command, returning its trimmed output whatever its exit status
/// (`firewall-cmd --query-port` says "no" with a failure status).
fn answer(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    Some(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn network(interfaces: &[Interface], checks: &mut Vec<Check>) {
    let connected: Vec<&Interface> = interfaces.iter().filter(|i| !i.ipv4.is_empty()).collect();
    if connected.is_empty() {
        checks.push(Check::new(
            Section::Network,
            "Connexion au réseau local",
            Status::Error,
            "Aucune interface réseau n’a d’adresse IPv4 : branchez le câble ou connectez-vous au Wi-Fi.",
        ));
        return;
    }
    let list: Vec<String> = connected
        .iter()
        .map(|i| {
            let kind = if i.wireless { "Wi-Fi" } else { "Ethernet" };
            let ips: Vec<String> = i.ipv4.iter().map(|ip| ip.to_string()).collect();
            format!("{} ({kind}) : {}", i.name, ips.join(", "))
        })
        .collect();
    checks.push(Check::new(
        Section::Network,
        "Connexion au réseau local",
        Status::Ok,
        list.join(" · "),
    ));
    checks.push(Check::new(
        Section::Network,
        "Même réseau que l’autre appareil",
        Status::Info,
        "LocalSend ne traverse pas Internet : le téléphone doit être sur le même réseau (même box). \
         Un réseau « invité » ou l’isolation des clients Wi-Fi de la box bloquent les échanges.",
    ));
}

fn firewall(input: &Input, checks: &mut Vec<Check>) {
    let port = input.localsend_port;
    let mut found = false;

    if answer("firewall-cmd", &["--state"]).as_deref() == Some("running") {
        found = true;
        let zones = active_zones();
        if zones.is_empty() {
            checks.push(Check::new(
                Section::Firewall,
                "firewalld",
                Status::Warning,
                "firewalld tourne, mais aucune zone active n’a été trouvée.",
            ));
        }
        for zone in zones {
            let tcp = answer(
                "firewall-cmd",
                &[
                    &format!("--zone={zone}"),
                    &format!("--query-port={port}/tcp"),
                ],
            );
            let udp = answer(
                "firewall-cmd",
                &[
                    &format!("--zone={zone}"),
                    &format!("--query-port={port}/udp"),
                ],
            );
            let open = |a: &Option<String>| a.as_deref() == Some("yes");
            if open(&tcp) && open(&udp) {
                checks.push(Check::new(
                    Section::Firewall,
                    &format!("firewalld, zone {zone}"),
                    Status::Ok,
                    format!("Le port {port} (TCP et UDP) de LocalSend est ouvert."),
                ));
            } else {
                let missing = match (open(&tcp), open(&udp)) {
                    (false, false) => "TCP et UDP",
                    (false, true) => "TCP",
                    _ => "UDP",
                };
                let script = format!(
                    "firewall-cmd --permanent --zone={zone} --add-port={port}/tcp --add-port={port}/udp \
                     && firewall-cmd --reload"
                );
                checks.push(
                    Check::new(
                        Section::Firewall,
                        &format!("firewalld, zone {zone}"),
                        Status::Error,
                        format!(
                            "Le port {port} ({missing}) est fermé : les autres appareils ne peuvent \
                             ni voir ni joindre Hulotte."
                        ),
                    )
                    .with_fix(Fix::Run {
                        label: "Ouvrir le port".into(),
                        argv: vec!["sh".into(), "-c".into(), script],
                    }),
                );
            }
        }
    }

    if ufw_enabled() {
        found = true;
        checks.push(
            Check::new(
                Section::Firewall,
                "ufw",
                Status::Warning,
                format!(
                    "ufw est actif ; ses règles ne se lisent qu’en administrateur. \
                     Vérifiez que le port {port} (TCP et UDP) est autorisé."
                ),
            )
            .with_fix(Fix::Copy {
                label: "Copier la commande".into(),
                text: format!("sudo ufw allow {port}/tcp && sudo ufw allow {port}/udp"),
            }),
        );
    }

    if !found {
        checks.push(Check::new(
            Section::Firewall,
            "Pare-feu",
            Status::Ok,
            "Ni firewalld ni ufw ne sont actifs : rien ne bloque LocalSend.",
        ));
    }
}

fn active_zones() -> Vec<String> {
    let Some(out) = output("firewall-cmd", &["--get-active-zones"]) else {
        return Vec::new();
    };
    // Zone names are unindented, their details indented below them.
    out.lines()
        .filter(|l| !l.is_empty() && !l.starts_with(char::is_whitespace))
        .map(|l| l.split_whitespace().next().unwrap_or_default().to_string())
        .collect()
}

fn ufw_enabled() -> bool {
    std::fs::read_to_string("/etc/ufw/ufw.conf")
        .map(|conf| {
            conf.lines()
                .any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))
        })
        .unwrap_or(false)
}

fn localsend(input: &Input, interfaces: &[Interface], checks: &mut Vec<Check>) {
    let port = input.localsend_port;
    if !input.localsend_enabled {
        checks.push(Check::new(
            Section::LocalSend,
            "LocalSend",
            Status::Info,
            "Désactivé dans les Préférences.",
        ));
        return;
    }

    let official = official_localsend_running();
    if input.localsend_listening {
        checks.push(Check::new(
            Section::LocalSend,
            "Serveur LocalSend",
            Status::Ok,
            format!("Hulotte écoute sur le port {port}."),
        ));
    } else {
        match TcpListener::bind(("0.0.0.0", port)) {
            Ok(_) => checks.push(Check::new(
                Section::LocalSend,
                "Serveur LocalSend",
                Status::Info,
                format!(
                    "Le port {port} est libre : activez la visibilité pour que Hulotte l’utilise."
                ),
            )),
            Err(err) => {
                let owner = port_owner(port);
                let check = match owner.as_deref() {
                    Some("hulotte") => Check::new(
                        Section::LocalSend,
                        "Serveur LocalSend",
                        Status::Ok,
                        format!("Le port {port} est utilisé par Hulotte."),
                    ),
                    Some("localsend_app" | "localsend") => Check::new(
                        Section::LocalSend,
                        "Serveur LocalSend",
                        Status::Error,
                        format!(
                            "Le port {port} est pris par l’appli LocalSend officielle : quittez-la, \
                             ou choisissez un autre port dans les Préférences."
                        ),
                    ),
                    _ => {
                        let who = match (owner, official) {
                            (Some(name), _) => format!("le programme « {name} »"),
                            (None, true) => "l’appli LocalSend officielle".to_string(),
                            (None, false) => format!("un autre programme ({err})"),
                        };
                        Check::new(
                            Section::LocalSend,
                            "Serveur LocalSend",
                            Status::Error,
                            format!(
                                "Le port {port} est pris par {who} : fermez-le, ou choisissez un \
                                 autre port dans les Préférences."
                            ),
                        )
                    }
                };
                checks.push(check);
            }
        }
    }
    if official && input.localsend_listening {
        checks.push(Check::new(
            Section::LocalSend,
            "Appli LocalSend officielle",
            Status::Warning,
            "Elle est ouverte en même temps que Hulotte : sur ce PC, une seule des deux recevra.",
        ));
    }

    // Multicast: what makes devices appear by themselves.
    let lan: Vec<Ipv4Addr> = interfaces
        .iter()
        .flat_map(|i| i.ipv4.iter().copied())
        .collect();
    let joined = UdpSocket::bind(("0.0.0.0", 0)).ok().is_some_and(|socket| {
        lan.iter()
            .any(|ip| socket.join_multicast_v4(&LOCALSEND_GROUP, ip).is_ok())
    });
    checks.push(if joined {
        Check::new(
            Section::LocalSend,
            "Découverte des appareils (multicast)",
            Status::Ok,
            format!("Le groupe {LOCALSEND_GROUP} est joignable."),
        )
    } else {
        Check::new(
            Section::LocalSend,
            "Découverte des appareils (multicast)",
            Status::Warning,
            "Impossible de rejoindre le groupe multicast : Hulotte cherchera les appareils en balayant \
             le réseau, ce qui est plus lent.",
        )
    });

    checks.push(match writable(&input.download_dir) {
        Ok(()) => Check::new(
            Section::LocalSend,
            "Dossier de réception",
            Status::Ok,
            input.download_dir.display().to_string(),
        ),
        Err(err) => Check::new(
            Section::LocalSend,
            "Dossier de réception",
            Status::Error,
            format!(
                "{} n’est pas accessible en écriture ({err}) : choisissez-en un autre dans les Préférences.",
                input.download_dir.display()
            ),
        ),
    });

    let fingerprint = std::fs::read_to_string(input.identity_dir.join("fingerprint")).ok();
    checks.push(match fingerprint {
        Some(fp) => Check::new(
            Section::LocalSend,
            "Identité de cet appareil",
            Status::Ok,
            format!(
                "Empreinte {}…",
                fp.trim().chars().take(16).collect::<String>()
            ),
        ),
        None => Check::new(
            Section::LocalSend,
            "Identité de cet appareil",
            Status::Info,
            "Elle sera créée au premier démarrage de LocalSend.",
        ),
    });
}

/// The name of the process listening on a TCP port, when `ss` can tell
/// (it can for this user's own processes).
fn port_owner(port: u16) -> Option<String> {
    let out = output("ss", &["-Hltnp", &format!("sport = :{port}")])?;
    let start = out.find("((\"")? + 3;
    let end = out[start..].find('"')? + start;
    Some(out[start..end].to_string())
}

fn writable(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let probe = dir.join(format!(".hulotte-probe-{}", std::process::id()));
    std::fs::write(&probe, b"")?;
    std::fs::remove_file(&probe)
}

/// The official LocalSend app (Flatpak, AppImage or package) is running.
fn official_localsend_running() -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries.flatten().any(|entry| {
        std::fs::read_to_string(entry.path().join("comm"))
            .map(|comm| {
                let comm = comm.trim();
                comm == "localsend_app" || comm == "localsend"
            })
            .unwrap_or(false)
    })
}

/// What owly's hardware table says about a Wi-Fi driver.
fn owly_support(driver: &str) -> (Status, &'static str) {
    match driver {
        "iwlwifi" => (
            Status::Ok,
            "pris en charge par owly (mode exclusif : le Wi-Fi normal est coupé pendant AirDrop)",
        ),
        "mt7925e" | "rtw89_8852ae" | "rtw89_8852be" | "rtw89_8852ce" | "rtw89_8851be" | "ath9k" => {
            (
                Status::Ok,
                "pris en charge par owly, le Wi-Fi normal reste connecté",
            )
        }
        "ath9k_htc" => (
            Status::Ok,
            "pris en charge par owly (option à activer), en 2,4 GHz",
        ),
        "mt76x2u" | "rtw89_8922ae" | "rtw88_8822be" => {
            (Status::Ok, "pris en charge par owly (mode exclusif)")
        }
        "mt7921e" | "mt7921u" => (
            Status::Warning,
            "instable avec owly (mode exclusif en option seulement)",
        ),
        "rtw88_8821ce" | "rtw88_8821au" | "ath11k_pci" | "ath12k_pci" => (
            Status::Error,
            "ne fonctionne pas avec owly d’après ses tests",
        ),
        _ => (
            Status::Warning,
            "absent de la liste testée par owly : à essayer avec `owly test-card`",
        ),
    }
}

fn airdrop(input: &Input, interfaces: &[Interface], checks: &mut Vec<Check>) {
    // Wireless cards, up or not.
    let mut cards: Vec<(String, Option<String>)> = interfaces
        .iter()
        .filter(|i| i.wireless)
        .map(|i| (i.name.clone(), i.driver.clone()))
        .collect();
    if let Ok(entries) = std::fs::read_dir("/sys/class/net") {
        for entry in entries.flatten() {
            let dir = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if (dir.join("wireless").exists() || dir.join("phy80211").exists())
                && !cards.iter().any(|(n, _)| *n == name)
            {
                let driver = std::fs::read_link(dir.join("device/driver"))
                    .ok()
                    .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
                cards.push((name, driver));
            }
        }
    }
    if cards.is_empty() {
        checks.push(Check::new(
            Section::AirDrop,
            "Carte Wi-Fi",
            // Not a fault: LocalSend works without one, only AirDrop needs it.
            Status::Info,
            "Aucune carte Wi-Fi : sans elle, pas d’AirDrop (il en faut une compatible owly, par exemple \
             une Intel AX210). LocalSend, lui, marche aussi en Ethernet.",
        ));
    }
    for (name, driver) in &cards {
        let (status, verdict) = match driver {
            Some(driver) => owly_support(driver),
            None => (Status::Warning, "pilote inconnu"),
        };
        checks.push(Check::new(
            Section::AirDrop,
            "Carte Wi-Fi",
            status,
            format!("{name} ({}) : {verdict}", driver.as_deref().unwrap_or("?")),
        ));
    }

    let owly = detect_owly();
    checks.push(match &owly {
        Some(install) => Check::new(
            Section::AirDrop,
            "owly",
            Status::Ok,
            format!("Installé : {}.", install.describe()),
        ),
        None => Check::new(
            Section::AirDrop,
            "owly",
            Status::Info,
            "Pas installé : AirDrop en a besoin (github.com/t4t5/owly, paquets pour Fedora, \
             Debian, Ubuntu, Arch et NixOS).",
        ),
    });
    if let (Some(install), true) = (&owly, input.airdrop_enabled)
        && let Some(cli) = &install.cli
    {
        checks.push(
            Check::new(
                Section::AirDrop,
                "Compatibilité de la carte",
                Status::Info,
                "owly peut tester la carte en détail et dire ce qui bloque.",
            )
            .with_fix(Fix::Copy {
                label: "Copier « owly doctor »".into(),
                text: format!("{} doctor", cli.display()),
            }),
        );
    }
    if owly.is_some() && input.airdrop_enabled {
        checks.push(Check::new(
            Section::AirDrop,
            "Pare-feu sur awdl0",
            Status::Info,
            format!(
                "Les iPhone envoient sur le port TCP {} de l’interface awdl0 : si un pare-feu \
                 la filtre, autorisez ce port (zone « trusted » sous firewalld).",
                crate::AIRDROP_RECEIVE_PORT
            ),
        ));
    }

    let bluetooth = std::fs::read_dir("/sys/class/bluetooth")
        .map(|mut d| d.next().is_some())
        .unwrap_or(false);
    checks.push(Check::new(
        Section::AirDrop,
        "Bluetooth",
        if bluetooth { Status::Ok } else { Status::Info },
        if bluetooth {
            "Un adaptateur Bluetooth est présent."
        } else {
            "Aucun adaptateur Bluetooth."
        },
    ));

    checks.push(Check::new(
        Section::AirDrop,
        "AirDrop dans Hulotte",
        Status::Info,
        match (
            input.airdrop_simulation,
            input.airdrop_enabled,
            owly.is_some(),
        ) {
            (true, _, _) => "Simulation activée : l’iPhone et le MacBook affichés sont fictifs.",
            (false, true, true) => "Activé, par owly.",
            (false, true, false) => "Inactif tant qu’owly n’est pas installé.",
            (false, false, _) => "Désactivé dans les Préférences.",
        },
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(dir: &Path) -> Input {
        Input {
            localsend_enabled: true,
            localsend_port: 53317,
            localsend_listening: false,
            download_dir: dir.join("dl"),
            identity_dir: dir.join("id"),
            airdrop_enabled: true,
            airdrop_simulation: false,
        }
    }

    #[test]
    fn every_section_reports_and_the_report_lists_them() {
        let dir = std::env::temp_dir().join(format!("hulotte-diag-{}", std::process::id()));
        let checks = run(&input(&dir));
        for section in [
            Section::Network,
            Section::Firewall,
            Section::LocalSend,
            Section::AirDrop,
        ] {
            assert!(
                checks.iter().any(|c| c.section == section),
                "{section:?} missing"
            );
        }
        let text = report(&checks);
        assert!(text.contains("## Pare-feu") && text.contains("## LocalSend"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_taken_port_is_an_error() {
        let dir = std::env::temp_dir().join(format!("hulotte-diag-port-{}", std::process::id()));
        let busy = TcpListener::bind(("0.0.0.0", 0)).unwrap();
        let mut input = input(&dir);
        input.localsend_port = busy.local_addr().unwrap().port();
        let checks = run(&input);
        let server = checks
            .iter()
            .find(|c| c.title == "Serveur LocalSend")
            .unwrap();
        assert_eq!(server.status, Status::Error);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn known_cards_get_owly_verdicts() {
        assert_eq!(owly_support("iwlwifi").0, Status::Ok);
        assert_eq!(owly_support("mt7921e").0, Status::Warning);
        assert_eq!(owly_support("rtw88_8821ce").0, Status::Error);
    }
}
