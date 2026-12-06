//! Hulotte's settings, in ~/.config/hulotte/settings.ini, and the backends
//! they describe.

use std::path::PathBuf;

use gtk::glib;
use hulotte_core::Handle;
use hulotte_core::diagnostic::detect_owly;
use hulotte_core::fake::FakeBackend;
use hulotte_core::localsend::{LocalSendBackend, LocalSendConfig};
use hulotte_core::multi::Multi;
use hulotte_core::owly::{OwlyBackend, OwlyConfig};

const GROUP: &str = "hulotte";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The name other devices show for this one.
    pub alias: String,
    pub download_dir: PathBuf,
    pub localsend: bool,
    pub localsend_port: u16,
    /// AirDrop through owly, when owly is installed.
    pub airdrop: bool,
    /// The simulated AirDrop, for development: no switch in the
    /// Preferences, `airdrop-simulation=true` in settings.ini or
    /// HULOTTE_SIMULATION=1 turn it on.
    pub airdrop_simulation: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            alias: format!("Hulotte – {}", glib::host_name()),
            download_dir: glib::user_special_dir(glib::UserDirectory::Downloads)
                .unwrap_or_else(glib::home_dir),
            localsend: true,
            localsend_port: 53317,
            airdrop: true,
            airdrop_simulation: std::env::var_os("HULOTTE_SIMULATION").is_some_and(|v| v == "1"),
        }
    }
}

fn config_dir() -> PathBuf {
    glib::user_config_dir().join("hulotte")
}

/// Where the LocalSend TLS identity is kept.
pub fn identity_dir() -> PathBuf {
    config_dir().join("localsend")
}

fn path() -> PathBuf {
    config_dir().join("settings.ini")
}

impl Settings {
    /// The saved settings; defaults for what is missing or unreadable.
    pub fn load() -> Settings {
        let mut settings = Settings::default();
        let file = glib::KeyFile::new();
        if file
            .load_from_file(path(), glib::KeyFileFlags::NONE)
            .is_err()
        {
            return settings;
        }
        if let Ok(alias) = file.string(GROUP, "alias")
            && !alias.trim().is_empty()
        {
            settings.alias = alias.to_string();
        }
        if let Ok(dir) = file.string(GROUP, "download-dir")
            && !dir.is_empty()
        {
            settings.download_dir = PathBuf::from(dir.as_str());
        }
        if let Ok(on) = file.boolean(GROUP, "localsend") {
            settings.localsend = on;
        }
        if let Ok(port) = file.integer(GROUP, "localsend-port")
            && let Ok(port) = u16::try_from(port)
            && port >= 1024
        {
            settings.localsend_port = port;
        }
        if let Ok(on) = file.boolean(GROUP, "airdrop") {
            settings.airdrop = on;
        }
        if let Ok(true) = file.boolean(GROUP, "airdrop-simulation") {
            settings.airdrop_simulation = true;
        }
        settings
    }

    pub fn save(&self) -> Result<(), glib::Error> {
        let file = glib::KeyFile::new();
        file.set_string(GROUP, "alias", &self.alias);
        file.set_string(GROUP, "download-dir", &self.download_dir.to_string_lossy());
        file.set_boolean(GROUP, "localsend", self.localsend);
        file.set_integer(GROUP, "localsend-port", i32::from(self.localsend_port));
        file.set_boolean(GROUP, "airdrop", self.airdrop);
        std::fs::create_dir_all(config_dir())
            .map_err(|err| glib::Error::new(glib::FileError::Failed, &err.to_string()))?;
        file.save_to_file(path())
    }

    /// Starts the backends these settings ask for.
    pub fn start_backends(&self) -> std::io::Result<Handle> {
        hulotte_core::debug!("réglages : {self:?}");
        hulotte_core::debug!("owly : {:?}", detect_owly());
        let mut multi = Multi::new();
        if self.airdrop_simulation {
            multi.add(FakeBackend::new(&self.download_dir))?;
        } else if self.airdrop_active() {
            multi.add(OwlyBackend::new(OwlyConfig {
                alias: self.alias.clone(),
                download_dir: self.download_dir.clone(),
                state_dir: config_dir().join("airdrop"),
            }))?;
        }
        if self.localsend {
            let mut config =
                LocalSendConfig::new(self.alias.clone(), &self.download_dir, identity_dir());
            config.port = self.localsend_port;
            multi.add(LocalSendBackend::new(config))?;
        }
        hulotte_core::spawn(multi)
    }

    /// Whether anything can be visible at all.
    pub fn any_transport(&self) -> bool {
        self.localsend || self.airdrop_simulation || self.airdrop_active()
    }

    /// AirDrop is wanted, and owly is there to do it.
    pub fn airdrop_active(&self) -> bool {
        self.airdrop && detect_owly().is_some()
    }

    /// What is on, for the window's subtitle: "LocalSend · AirDrop".
    pub fn transports(&self) -> String {
        let mut on = Vec::new();
        if self.localsend {
            on.push("LocalSend");
        }
        if self.airdrop_simulation {
            on.push("AirDrop (simulation)");
        } else if self.airdrop_active() {
            on.push("AirDrop");
        }
        if on.is_empty() {
            "Rien d’activé : voir les Préférences".to_string()
        } else {
            on.join(" · ")
        }
    }
}
