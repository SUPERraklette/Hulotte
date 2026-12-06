//! Hulotte's settings, in ~/.config/hulotte/settings.ini, and the backends
//! they describe.

use std::path::PathBuf;

use gtk::glib;
use hulotte_core::Handle;
use hulotte_core::fake::FakeBackend;
use hulotte_core::localsend::{LocalSendBackend, LocalSendConfig};
use hulotte_core::multi::Multi;

const GROUP: &str = "hulotte";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// The name other devices show for this one.
    pub alias: String,
    pub download_dir: PathBuf,
    pub localsend: bool,
    pub localsend_port: u16,
    /// The simulated AirDrop, until owly and a Wi-Fi card are there.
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
            airdrop_simulation: false,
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
        if let Ok(on) = file.boolean(GROUP, "airdrop-simulation") {
            settings.airdrop_simulation = on;
        }
        settings
    }

    pub fn save(&self) -> Result<(), glib::Error> {
        let file = glib::KeyFile::new();
        file.set_string(GROUP, "alias", &self.alias);
        file.set_string(GROUP, "download-dir", &self.download_dir.to_string_lossy());
        file.set_boolean(GROUP, "localsend", self.localsend);
        file.set_integer(GROUP, "localsend-port", i32::from(self.localsend_port));
        file.set_boolean(GROUP, "airdrop-simulation", self.airdrop_simulation);
        std::fs::create_dir_all(config_dir())
            .map_err(|err| glib::Error::new(glib::FileError::Failed, &err.to_string()))?;
        file.save_to_file(path())
    }

    /// Starts the backends these settings ask for.
    pub fn start_backends(&self) -> std::io::Result<Handle> {
        let mut multi = Multi::new();
        if self.airdrop_simulation {
            multi.add(FakeBackend::new(&self.download_dir))?;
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
        self.localsend || self.airdrop_simulation
    }
}
