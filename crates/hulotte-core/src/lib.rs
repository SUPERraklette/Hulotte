//! What the Hulotte UI and an AirDrop backend say to each other.
//!
//! The UI never talks to owly directly. It sends [`Command`]s and reads
//! [`Event`]s through a [`Handle`]; the backend runs on its own thread with
//! its own tokio runtime, so the GTK main loop never blocks on the radio.
//!
//! Two backends implement [`Backend`]:
//! - [`fake::FakeBackend`], a simulated owly (radio, peers, an iPhone that
//!   sends files), to build and test the UI without a Wi-Fi card;
//! - the real one, later: owlyd's D-Bus API (`io.github.t4t5.Owly.Radio1`) for
//!   the radio and the `owly-airdrop` crate for the protocol.
//!
//! Every string that comes from a peer (names, models, file names) is the
//! sender's: the UI must display it as plain text, never as markup.

pub mod debug;
pub mod diagnostic;

/// The TCP port the AirDrop receiver listens on, on `awdl0`.
pub const AIRDROP_RECEIVE_PORT: u16 = 8771;
pub mod fake;
#[cfg(feature = "localsend")]
pub mod localsend;
pub mod multi;
#[cfg(feature = "owly")]
pub mod owly;

use std::fmt;
use std::future::Future;
use std::path::PathBuf;
use std::thread;

/// Identifies a nearby device for as long as the backend sees it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PeerId(pub String);

impl fmt::Display for PeerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a device is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    AirDrop,
    LocalSend,
}

impl Transport {
    pub fn label(self) -> &'static str {
        match self {
            Transport::AirDrop => "AirDrop",
            Transport::LocalSend => "LocalSend",
        }
    }
}

/// A device that can receive from us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    /// Unique across backends: each one prefixes its own ids.
    pub id: PeerId,
    pub transport: Transport,
    /// The name its owner gave it, such as "iPhone de Marie".
    pub name: String,
    /// The hardware model, such as "iPhone", when it says.
    pub model: Option<String>,
}

/// The AWDL radio, as owlyd's `State` property reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RadioState {
    Idle,
    Starting,
    Up,
    Stopping,
}

/// One file a sender offers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OfferedFile {
    pub name: String,
    pub size: u64,
}

/// Someone wants to send us something. Answer with [`Command::Answer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingRequest {
    pub id: u64,
    pub transport: Transport,
    pub sender_name: String,
    pub sender_model: Option<String>,
    pub files: Vec<OfferedFile>,
}

impl IncomingRequest {
    pub fn total_size(&self) -> u64 {
        self.files.iter().map(|f| f.size).sum()
    }
}

/// What the UI asks the backend to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Bring the radio up and listen for senders, or take it down.
    SetVisible(bool),
    /// Answer an [`Event::Incoming`].
    Answer { id: u64, accept: bool },
    /// Send files. `transfer` is chosen by the UI, to match the events that
    /// follow.
    Send {
        transfer: u64,
        peer: PeerId,
        paths: Vec<PathBuf>,
    },
    /// Stop the backend: it takes the radio down and its thread ends.
    Shutdown,
}

/// What the backend tells the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A transport came up or went down. For LocalSend, "up" means its
    /// server and discovery run.
    Radio {
        transport: Transport,
        state: RadioState,
        reason: String,
    },
    PeerFound(Peer),
    PeerLost(PeerId),
    /// Someone asks to send us files.
    Incoming(IncomingRequest),
    /// The sender gave up, or the prompt timed out, before an answer.
    IncomingWithdrawn {
        id: u64,
    },
    ReceiveProgress {
        id: u64,
        received: u64,
        total: u64,
    },
    /// Accepted files are in place.
    Received {
        id: u64,
        paths: Vec<PathBuf>,
    },
    /// A text message (LocalSend's "message" share): nothing to accept.
    Message {
        from: String,
        text: String,
    },
    /// Links were shared: offer them, never open them unasked.
    ReceivedUrls {
        id: u64,
        urls: Vec<String>,
    },
    ReceiveFailed {
        id: u64,
        reason: String,
    },
    SendAccepted {
        transfer: u64,
    },
    SendProgress {
        transfer: u64,
        sent: u64,
        total: u64,
    },
    SendDone {
        transfer: u64,
    },
    SendFailed {
        transfer: u64,
        reason: String,
    },
    /// Something went wrong that belongs to no transfer.
    Error(String),
}

/// The backend's two ends, as it sees them.
pub struct Channels {
    pub commands: async_channel::Receiver<Command>,
    pub events: async_channel::Sender<Event>,
}

/// An AirDrop implementation the UI can drive.
pub trait Backend: Send + 'static {
    /// Serves commands until [`Command::Shutdown`] or until the UI drops its
    /// [`Handle`]. Runs on the backend's own thread, inside a current-thread
    /// tokio runtime.
    fn run(self, channels: Channels) -> impl Future<Output = ()>;
}

/// The UI's ends of a running backend.
#[derive(Clone)]
pub struct Handle {
    commands: async_channel::Sender<Command>,
    pub events: async_channel::Receiver<Event>,
}

impl Handle {
    /// Queues a command. Never blocks; fails only once the backend is gone.
    pub fn send(&self, command: Command) -> Result<(), BackendGone> {
        self.commands.try_send(command).map_err(|_| BackendGone)
    }
}

/// The backend's thread has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BackendGone;

impl fmt::Display for BackendGone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the AirDrop backend has stopped")
    }
}

impl std::error::Error for BackendGone {}

/// Starts `backend` on a thread of its own.
pub fn spawn<B: Backend>(backend: B) -> std::io::Result<Handle> {
    let (command_tx, command_rx) = async_channel::unbounded();
    let (event_tx, event_rx) = async_channel::unbounded();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    thread::Builder::new()
        .name("hulotte-backend".into())
        .spawn(move || {
            runtime.block_on(backend.run(Channels {
                commands: command_rx,
                events: event_tx,
            }))
        })?;
    Ok(Handle {
        commands: command_tx,
        events: event_rx,
    })
}

/// "1,5 Mo"-style sizes, in decimal units as GNOME shows them.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["ko", "Mo", "Go", "To"];
    if bytes < 1000 {
        return format!("{bytes} octets");
    }
    let mut value = bytes as f64 / 1000.0;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let text = if value < 10.0 {
        format!("{value:.1}")
    } else {
        format!("{value:.0}")
    };
    format!("{} {}", text.replace('.', ","), UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::format_size;

    #[test]
    fn sizes_read_like_gnome() {
        assert_eq!(format_size(12), "12 octets");
        assert_eq!(format_size(1_500), "1,5 ko");
        assert_eq!(format_size(2_400_000), "2,4 Mo");
        assert_eq!(format_size(48_000_000), "48 Mo");
        assert_eq!(format_size(3_000_000_000), "3,0 Go");
    }
}
