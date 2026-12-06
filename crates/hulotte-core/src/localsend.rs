//! LocalSend, through LocalSend's own Rust core (`packages/core` of
//! github.com/localsend/localsend), as their CLI uses it.
//!
//! Visible means: the HTTPS server listens (port 53317 by default) and the
//! discovery answers and sends multicast announcements. The TLS identity is
//! kept between runs, so other devices recognise this one (favourites).

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::StreamExt;
use localsend::discovery::{
    DEFAULT_DISCOVERY_TIMEOUT, DeviceChannel, DeviceIdentity, DiscoveredDevice, DiscoveryConfig,
    DiscoveryEvent, DiscoveryHandle, HttpChannel,
};
use localsend::http::client::ClientError;
use localsend::http::client::v2::LsHttpClientV2;
use localsend::http::dto_v2::{PrepareUploadRequestDtoV2, RegisterDtoV2};
use localsend::http::server::common::save::FileUploadTarget;
use localsend::http::server::v2::{PrepareUploadDecisionV2, ServerEventV2, SessionEndReasonV2};
use localsend::http::server::web::WebConfig;
use localsend::http::server::{ServerConfigV2, ServerHandle, TlsConfig, start_with_port};
use localsend::http::state::ClientInfo;
use localsend::model::discovery::{DeviceType, PROTOCOL_VERSION_V2, ProtocolType};
use localsend::model::transfer::{FileContent, FileDto, FileMetadata};
use localsend::multicast::MulticastDevice;
use localsend::multicast::{DEFAULT_MULTICAST_GROUP, DEFAULT_MULTICAST_GROUP_V6, DEFAULT_PORT};
use localsend::util::interface::{InterfaceFilter, local_interface_addresses};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::{
    Backend, Channels, Command, Event, IncomingRequest, OfferedFile, Peer, PeerId, RadioState,
    Transport,
};

/// Peer ids of this backend start with this.
const PEER_PREFIX: &str = "localsend:";
/// How often this device announces itself again while visible.
const REANNOUNCE: Duration = Duration::from_secs(30);
/// The longest text accepted as a message.
const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct LocalSendConfig {
    /// The name other devices show for this one.
    pub alias: String,
    /// The HTTPS port, 53317 unless another LocalSend runs here.
    pub port: u16,
    pub download_dir: PathBuf,
    /// Where the TLS identity is kept, such as ~/.config/hulotte/localsend.
    pub identity_dir: PathBuf,
}

impl LocalSendConfig {
    pub fn new(
        alias: impl Into<String>,
        download_dir: impl Into<PathBuf>,
        identity_dir: impl Into<PathBuf>,
    ) -> Self {
        LocalSendConfig {
            alias: alias.into(),
            port: DEFAULT_PORT,
            download_dir: download_dir.into(),
            identity_dir: identity_dir.into(),
        }
    }
}

pub struct LocalSendBackend {
    config: LocalSendConfig,
}

impl LocalSendBackend {
    pub fn new(config: LocalSendConfig) -> Self {
        LocalSendBackend { config }
    }
}

/// This device's TLS identity: its certificate's hash is its fingerprint.
#[derive(Clone)]
struct Identity {
    cert_pem: String,
    key_pem: String,
    fingerprint: String,
}

impl Identity {
    fn load_or_create(dir: &Path) -> std::io::Result<Identity> {
        let (cert, key, fingerprint) = (
            dir.join("cert.pem"),
            dir.join("key.pem"),
            dir.join("fingerprint"),
        );
        if let (Ok(cert_pem), Ok(key_pem), Ok(fingerprint)) = (
            std::fs::read_to_string(&cert),
            std::fs::read_to_string(&key),
            std::fs::read_to_string(&fingerprint),
        ) {
            return Ok(Identity {
                cert_pem,
                key_pem,
                fingerprint: fingerprint.trim().to_string(),
            });
        }
        let generated =
            localsend::crypto::cert::generate_self_signed().map_err(std::io::Error::other)?;
        std::fs::create_dir_all(dir)?;
        write_private(&key, &generated.private_key_pem)?;
        std::fs::write(&cert, &generated.certificate_pem)?;
        std::fs::write(&fingerprint, &generated.fingerprint)?;
        Ok(Identity {
            cert_pem: generated.certificate_pem,
            key_pem: generated.private_key_pem,
            fingerprint: generated.fingerprint,
        })
    }
}

fn write_private(path: &Path, contents: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(contents.as_bytes())
}

/// What this device says about itself.
struct Me {
    alias: String,
    port: u16,
    identity: Identity,
}

impl Me {
    fn register_dto(&self) -> RegisterDtoV2 {
        RegisterDtoV2 {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Linux".to_string()),
            device_type: Some(DeviceType::Desktop),
            fingerprint: self.identity.fingerprint.clone(),
            port: self.port,
            protocol: ProtocolType::Https,
            download: false,
        }
    }

    fn multicast_device(&self) -> MulticastDevice {
        MulticastDevice {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Linux".to_string()),
            device_type: Some(DeviceType::Desktop),
            fingerprint: self.identity.fingerprint.clone(),
            port: self.port,
            protocol: ProtocolType::Https,
            download: false,
        }
    }

    fn client_info(&self) -> ClientInfo {
        ClientInfo {
            alias: self.alias.clone(),
            version: PROTOCOL_VERSION_V2.to_string(),
            device_model: Some("Linux".to_string()),
            device_type: Some(DeviceType::Desktop),
            token: self.identity.fingerprint.clone(),
        }
    }
}

/// The server and the discovery, while visible.
struct Running {
    server_stop: oneshot::Sender<()>,
    discovery: Arc<DiscoveryHandle>,
    discovery_stop: oneshot::Sender<()>,
    announcer: tokio::task::JoinHandle<()>,
    server: Arc<ServerHandle>,
}

/// An offer waiting for the user.
struct Pending {
    id: u64,
    decision_tx: oneshot::Sender<PrepareUploadDecisionV2>,
    file_ids: HashSet<String>,
    sizes: HashMap<String, u64>,
}

/// An accepted offer, while its files arrive.
struct Receiving {
    id: u64,
    total: u64,
    sizes: HashMap<String, u64>,
    received: HashMap<String, u64>,
    paths: Vec<PathBuf>,
    failures: Vec<String>,
}

/// What the tasks of this backend tell its loop.
enum Internal {
    FileProgress {
        session_id: String,
        file_id: String,
        bytes: u64,
    },
    FileDone {
        session_id: String,
        file_id: String,
        path: PathBuf,
        result: Result<(), String>,
    },
}

struct State {
    config: LocalSendConfig,
    me: Option<Arc<Me>>,
    events: async_channel::Sender<Event>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    server_tx: mpsc::Sender<ServerEventV2>,
    discovery_tx: mpsc::Sender<DiscoveryEvent>,
    running: Option<Running>,
    peers: HashMap<String, Peer>,
    /// By session id.
    pending: HashMap<String, Pending>,
    /// By the id the UI knows: session id.
    pending_by_id: HashMap<u64, String>,
    receiving: HashMap<String, Receiving>,
    next_id: u64,
}

impl Backend for LocalSendBackend {
    async fn run(self, channels: Channels) {
        let Channels { commands, events } = channels;
        let (internal_tx, mut internal_rx) = mpsc::unbounded_channel();
        let (server_tx, mut server_rx) = mpsc::channel(32);
        let (discovery_tx, mut discovery_rx) = mpsc::channel(32);
        let mut state = State {
            config: self.config,
            me: None,
            events,
            internal_tx,
            server_tx,
            discovery_tx,
            running: None,
            peers: HashMap::new(),
            pending: HashMap::new(),
            pending_by_id: HashMap::new(),
            receiving: HashMap::new(),
            next_id: 0,
        };

        loop {
            tokio::select! {
                command = commands.recv() => {
                    let command = command.unwrap_or(Command::Shutdown);
                    if matches!(command, Command::Shutdown) {
                        state.go_dark("arrêt de Hulotte").await;
                        return;
                    }
                    state.command(command).await;
                }
                Some(event) = server_rx.recv() => state.server_event(event),
                Some(event) = discovery_rx.recv() => state.discovery_event(event),
                Some(internal) = internal_rx.recv() => state.internal(internal),
            }
        }
    }
}

impl State {
    fn emit(&self, event: Event) {
        let _ = self.events.try_send(event);
    }

    fn radio(&self, state: RadioState, reason: &str) {
        self.emit(Event::Radio {
            transport: Transport::LocalSend,
            state,
            reason: reason.into(),
        });
    }

    async fn command(&mut self, command: Command) {
        match command {
            Command::SetVisible(true) => self.go_visible().await,
            Command::SetVisible(false) => self.go_dark("demandé par l’utilisateur").await,
            Command::Answer { id, accept } => self.answer(id, accept),
            Command::Send {
                transfer,
                peer,
                paths,
            } => self.send(transfer, peer, paths),
            Command::Shutdown => unreachable!("handled by the loop"),
        }
    }

    fn me(&mut self) -> Result<Arc<Me>, String> {
        if let Some(me) = &self.me {
            return Ok(me.clone());
        }
        let identity = Identity::load_or_create(&self.config.identity_dir).map_err(|err| {
            format!(
                "Identité LocalSend illisible dans {} : {err}",
                self.config.identity_dir.display()
            )
        })?;
        let me = Arc::new(Me {
            alias: self.config.alias.clone(),
            port: self.config.port,
            identity,
        });
        self.me = Some(me.clone());
        Ok(me)
    }

    async fn go_visible(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.radio(RadioState::Starting, "demandé par l’utilisateur");
        let me = match self.me() {
            Ok(me) => me,
            Err(reason) => {
                self.radio(RadioState::Idle, &reason);
                return;
            }
        };

        let (server_stop, server_stop_rx) = oneshot::channel();
        let server = start_with_port(
            me.port,
            Some(TlsConfig {
                cert: me.identity.cert_pem.clone(),
                private_key: me.identity.key_pem.clone(),
            }),
            me.client_info(),
            None,
            Some(ServerConfigV2 {
                pin: None,
                verify_checksums: true,
                event_tx: self.server_tx.clone(),
            }),
            WebConfig::default(),
            server_stop_rx,
        )
        .await;
        let server = match server {
            Ok(server) => Arc::new(server),
            Err(err) => {
                self.radio(
                    RadioState::Idle,
                    &format!(
                        "le port {} est déjà pris (l’appli LocalSend est-elle ouverte ?) : {err:#}",
                        me.port
                    ),
                );
                return;
            }
        };

        let (discovery_stop, discovery_stop_rx) = oneshot::channel();
        let discovery = Arc::new(
            localsend::discovery::start(
                DiscoveryConfig {
                    group: DEFAULT_MULTICAST_GROUP,
                    group_v6: Some(DEFAULT_MULTICAST_GROUP_V6),
                    port: DEFAULT_PORT,
                    interface_filter: InterfaceFilter::default(),
                    device: me.multicast_device(),
                    identity: DeviceIdentity {
                        cert_pem: me.identity.cert_pem.clone(),
                        private_key_pem: me.identity.key_pem.clone(),
                    },
                    timeout: DEFAULT_DISCOVERY_TIMEOUT,
                    event_tx: Some(self.discovery_tx.clone()),
                },
                discovery_stop_rx,
            )
            .await,
        );
        if let Some(err) = discovery.multicast_error() {
            self.emit(Event::Error(format!(
                "LocalSend : multicast indisponible, recherche des appareils par balayage du réseau ({err:#})"
            )));
        }

        // Announce, look for devices (multicast, then a subnet scan if nobody
        // answers), and announce again from time to time.
        let announcer = tokio::spawn({
            let discovery = discovery.clone();
            let port = me.port;
            async move {
                let ips: Vec<Ipv4Addr> =
                    local_interface_addresses(&InterfaceFilter::default()).unwrap_or_default();
                let _ = discovery
                    .discover_staged(
                        Vec::new(),
                        ips,
                        port,
                        ProtocolType::Https,
                        Duration::from_secs(1),
                    )
                    .await;
                loop {
                    tokio::time::sleep(REANNOUNCE).await;
                    discovery.announce().await;
                }
            }
        });

        self.running = Some(Running {
            server_stop,
            discovery,
            discovery_stop,
            announcer,
            server,
        });
        self.radio(RadioState::Up, "serveur LocalSend à l’écoute");
    }

    async fn go_dark(&mut self, reason: &str) {
        let Some(running) = self.running.take() else {
            return;
        };
        self.radio(RadioState::Stopping, reason);
        running.announcer.abort();
        for session_id in self.receiving.keys() {
            running.server.cancel_v2_session(session_id).await;
        }
        let _ = running.server_stop.send(());
        let _ = running.discovery_stop.send(());
        running.discovery.wait_stopped().await;
        running.server.wait_stopped().await;

        let pending: Vec<Pending> = self.pending.drain().map(|(_, p)| p).collect();

        for pending in pending {
            let _ = pending.decision_tx.send(PrepareUploadDecisionV2::Decline);
            self.emit(Event::IncomingWithdrawn { id: pending.id });
        }
        self.pending_by_id.clear();
        let receiving: Vec<Receiving> = self.receiving.drain().map(|(_, r)| r).collect();
        for receiving in receiving {
            self.emit(Event::ReceiveFailed {
                id: receiving.id,
                reason: "LocalSend a été désactivé".into(),
            });
        }
        let peers: Vec<Peer> = self.peers.drain().map(|(_, p)| p).collect();
        for peer in peers {
            self.emit(Event::PeerLost(peer.id));
        }
        self.radio(RadioState::Idle, reason);
    }

    fn discovery_event(&mut self, event: DiscoveryEvent) {
        match event {
            DiscoveryEvent::Discovered { device } | DiscoveryEvent::Updated { device } => {
                self.saw(&device)
            }
            DiscoveryEvent::Unreachable { .. } => {}
            DiscoveryEvent::MulticastFailed => self.emit(Event::Error(
                "LocalSend : le multicast s’est arrêté, les nouveaux appareils ne seront plus vus"
                    .into(),
            )),
        }
    }

    /// A device is around: list it, or update its name.
    fn saw(&mut self, device: &DiscoveredDevice) {
        if self
            .me
            .as_ref()
            .is_some_and(|me| me.identity.fingerprint == device.fingerprint)
        {
            return;
        }
        let peer = Peer {
            id: PeerId(format!("{PEER_PREFIX}{}", device.fingerprint)),
            transport: Transport::LocalSend,
            name: device.alias.clone(),
            model: device.device_model.clone(),
        };
        match self.peers.get(&device.fingerprint) {
            Some(known) if known == &peer => {}
            Some(_) => {
                // Renamed: the UI replaces the row.
                self.emit(Event::PeerLost(peer.id.clone()));
                self.peers.insert(device.fingerprint.clone(), peer.clone());
                self.emit(Event::PeerFound(peer));
            }
            None => {
                self.peers.insert(device.fingerprint.clone(), peer.clone());
                self.emit(Event::PeerFound(peer));
            }
        }
    }

    /// A device reached our server: it is around, and can be dialed back.
    fn confirmed(&mut self, host: String, info: &RegisterDtoV2) {
        let device = DiscoveredDevice {
            alias: info.alias.clone(),
            version: info.version.clone(),
            device_model: info.device_model.clone(),
            device_type: info.device_type.clone(),
            fingerprint: info.fingerprint.clone(),
            channel: DeviceChannel::Http(HttpChannel {
                host,
                port: info.port,
                protocol: info.protocol,
            }),
            download: info.download,
        };
        if let Some(running) = &self.running {
            let discovery = running.discovery.clone();
            let device = device.clone();
            tokio::spawn(async move {
                discovery.observe_inbound(device).await;
            });
        }
    }

    fn server_event(&mut self, event: ServerEventV2) {
        match event {
            ServerEventV2::Register { ip, info } => self.confirmed(ip.to_string(), &info),
            ServerEventV2::PrepareUpload {
                session_id,
                ip,
                info,
                sender_fingerprint,
                files,
                decision_tx,
            } => {
                if sender_fingerprint.is_some() {
                    self.confirmed(ip.to_string(), &info);
                }
                self.offer(session_id, info, files, decision_tx);
            }
            ServerEventV2::PrepareUploadAborted { session_id } => {
                if let Some(pending) = self.pending.remove(&session_id) {
                    self.pending_by_id.remove(&pending.id);
                    self.emit(Event::IncomingWithdrawn { id: pending.id });
                }
            }
            ServerEventV2::FileUpload {
                session_id,
                file_id,
                file,
                target_tx,
            } => self.file_upload(session_id, file_id, file, target_tx),
            ServerEventV2::SessionEnd { session_id, reason } => {
                self.session_end(&session_id, reason)
            }
            ServerEventV2::CancelReceived { .. } => {}
            ServerEventV2::ListenerFailed { error } => {
                self.emit(Event::Error(format!(
                    "LocalSend : le serveur s’est arrêté : {error}"
                )));
            }
        }
    }

    fn offer(
        &mut self,
        session_id: String,
        info: RegisterDtoV2,
        files: HashMap<String, FileDto>,
        decision_tx: oneshot::Sender<PrepareUploadDecisionV2>,
    ) {
        // A message: a single text whose content is its preview.
        if files.len() == 1 {
            let file = files.values().next().expect("one file");
            let is_text = file.file_type == "text" || file.file_type.starts_with("text/");
            if let (true, Some(text)) = (is_text, &file.preview)
                && text.len() <= MAX_MESSAGE_BYTES
            {
                let _ = decision_tx.send(PrepareUploadDecisionV2::Accept(HashSet::new()));
                self.emit(Event::Message {
                    from: info.alias,
                    text: text.clone(),
                });
                return;
            }
        }

        self.next_id += 1;
        let id = self.next_id;
        let mut offered: Vec<OfferedFile> = files
            .values()
            .map(|f| OfferedFile {
                name: f.file_name.clone(),
                size: f.size,
            })
            .collect();
        offered.sort_by(|a, b| a.name.cmp(&b.name));
        self.pending.insert(
            session_id.clone(),
            Pending {
                id,
                decision_tx,
                file_ids: files.keys().cloned().collect(),
                sizes: files.iter().map(|(id, f)| (id.clone(), f.size)).collect(),
            },
        );
        self.pending_by_id.insert(id, session_id);
        self.emit(Event::Incoming(IncomingRequest {
            id,
            transport: Transport::LocalSend,
            sender_name: info.alias,
            sender_model: info.device_model,
            files: offered,
        }));
    }

    fn answer(&mut self, id: u64, accept: bool) {
        let Some(session_id) = self.pending_by_id.remove(&id) else {
            return;
        };
        let Some(pending) = self.pending.remove(&session_id) else {
            return;
        };
        if !accept {
            let _ = pending.decision_tx.send(PrepareUploadDecisionV2::Decline);
            return;
        }
        let total = pending.sizes.values().sum();
        if pending
            .decision_tx
            .send(PrepareUploadDecisionV2::Accept(pending.file_ids))
            .is_err()
        {
            self.emit(Event::ReceiveFailed {
                id,
                reason: "L’expéditeur a abandonné".into(),
            });
            return;
        }
        self.receiving.insert(
            session_id,
            Receiving {
                id,
                total,
                sizes: pending.sizes,
                received: HashMap::new(),
                paths: Vec::new(),
                failures: Vec::new(),
            },
        );
    }

    fn file_upload(
        &mut self,
        session_id: String,
        file_id: String,
        file: FileDto,
        target_tx: oneshot::Sender<FileUploadTarget>,
    ) {
        if !self.receiving.contains_key(&session_id) {
            return; // Dropping target_tx fails the request.
        }
        let path = match create_unique(&self.config.download_dir, &file.file_name) {
            Ok(path) => path,
            Err(err) => {
                let _ = self.internal_tx.send(Internal::FileDone {
                    session_id,
                    file_id,
                    path: PathBuf::new(),
                    result: Err(format!(
                        "impossible de créer un fichier dans {} : {err}",
                        self.config.download_dir.display()
                    )),
                });
                return;
            }
        };
        let (result_tx, result_rx) = oneshot::channel();
        let (progress_tx, mut progress_rx) = mpsc::channel(8);
        if target_tx
            .send(FileUploadTarget::Path {
                path: path.clone(),
                result_tx,
                progress_tx: Some(progress_tx),
            })
            .is_err()
        {
            let _ = std::fs::remove_file(&path);
            return;
        }
        let internal = self.internal_tx.clone();
        tokio::spawn(async move {
            let progress = {
                let internal = internal.clone();
                let (session_id, file_id) = (session_id.clone(), file_id.clone());
                async move {
                    while let Some(bytes) = progress_rx.recv().await {
                        let _ = internal.send(Internal::FileProgress {
                            session_id: session_id.clone(),
                            file_id: file_id.clone(),
                            bytes,
                        });
                    }
                }
            };
            let (result, ()) = tokio::join!(result_rx, progress);
            let result = result.unwrap_or_else(|_| Err("transfert interrompu".into()));
            if result.is_err() {
                let _ = tokio::fs::remove_file(&path).await;
            }
            let _ = internal.send(Internal::FileDone {
                session_id,
                file_id,
                path,
                result,
            });
        });
    }

    fn internal(&mut self, internal: Internal) {
        match internal {
            Internal::FileProgress {
                session_id,
                file_id,
                bytes,
            } => {
                if let Some(r) = self.receiving.get_mut(&session_id) {
                    r.received.insert(file_id, bytes);
                    let event = Event::ReceiveProgress {
                        id: r.id,
                        received: r.received.values().sum(),
                        total: r.total,
                    };
                    self.emit(event);
                }
            }
            Internal::FileDone {
                session_id,
                file_id,
                path,
                result,
            } => {
                if let Some(r) = self.receiving.get_mut(&session_id) {
                    match result {
                        Ok(()) => {
                            let size = r.sizes.get(&file_id).copied().unwrap_or(0);
                            r.received.insert(file_id, size);
                            r.paths.push(path);
                        }
                        Err(err) => r.failures.push(err),
                    }
                }
            }
        }
    }

    fn session_end(&mut self, session_id: &str, reason: SessionEndReasonV2) {
        let Some(mut r) = self.receiving.remove(session_id) else {
            return;
        };
        r.paths.sort();
        match reason {
            SessionEndReasonV2::Cancelled => {
                for path in &r.paths {
                    let _ = std::fs::remove_file(path);
                }
                self.emit(Event::ReceiveFailed {
                    id: r.id,
                    reason: "L’expéditeur a annulé l’envoi".into(),
                });
            }
            SessionEndReasonV2::Finished if r.paths.is_empty() => self.emit(Event::ReceiveFailed {
                id: r.id,
                reason: r
                    .failures
                    .first()
                    .cloned()
                    .unwrap_or_else(|| "Aucun fichier reçu".into()),
            }),
            SessionEndReasonV2::Finished => {
                if !r.failures.is_empty() {
                    self.emit(Event::Error(format!(
                        "{} fichier(s) n’ont pas pu être reçus : {}",
                        r.failures.len(),
                        r.failures[0]
                    )));
                }
                self.emit(Event::Received {
                    id: r.id,
                    paths: r.paths,
                });
            }
        }
    }

    fn send(&mut self, transfer: u64, peer: PeerId, paths: Vec<PathBuf>) {
        let fail = |reason: &str| Event::SendFailed {
            transfer,
            reason: reason.into(),
        };
        let (Some(running), Some(me)) = (&self.running, self.me.clone()) else {
            self.emit(fail("LocalSend est désactivé"));
            return;
        };
        let Some(fingerprint) = peer.0.strip_prefix(PEER_PREFIX) else {
            self.emit(fail("Appareil inconnu"));
            return;
        };
        let Some(device) = running.discovery.device_by_fingerprint(fingerprint) else {
            self.emit(fail("L’appareil n’est plus à portée"));
            return;
        };
        let Some(http) = device.get_best_channel().and_then(|c| c.http()).cloned() else {
            self.emit(fail("Aucune adresse pour joindre l’appareil"));
            return;
        };
        let events = self.events.clone();
        tokio::spawn(async move {
            let event = match send_files(
                &me,
                &device.device.fingerprint,
                &http,
                paths,
                transfer,
                &events,
            )
            .await
            {
                Ok(()) => Event::SendDone { transfer },
                Err(reason) => Event::SendFailed { transfer, reason },
            };
            let _ = events.send(event).await;
        });
    }
}

/// Offers the files, then uploads those the receiver accepts, one by one.
async fn send_files(
    me: &Me,
    fingerprint: &str,
    http: &HttpChannel,
    paths: Vec<PathBuf>,
    transfer: u64,
    events: &async_channel::Sender<Event>,
) -> Result<(), String> {
    let mut files = HashMap::new();
    let mut sources = HashMap::new();
    for (index, path) in paths.into_iter().enumerate() {
        let metadata =
            std::fs::metadata(&path).map_err(|err| format!("{} : {err}", path.display()))?;
        if !metadata.is_file() {
            return Err(format!(
                "{} : les dossiers ne sont pas encore pris en charge par LocalSend dans Hulotte",
                path.display()
            ));
        }
        let id = format!("hulotte-{index}");
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| id.clone());
        files.insert(
            id.clone(),
            FileDto {
                id: id.clone(),
                file_name,
                size: metadata.len(),
                file_type: mime_guess::from_path(&path)
                    .first_or_octet_stream()
                    .to_string(),
                sha256: None,
                preview: None,
                metadata: FileMetadata::from_fs_metadata(&metadata),
            },
        );
        sources.insert(id, path);
    }

    let protocol = http.protocol;
    let expected = match protocol {
        ProtocolType::Https => Some(fingerprint.to_string()),
        ProtocolType::Http => None,
    };
    let client =
        LsHttpClientV2::try_new(&me.identity.key_pem, &me.identity.cert_pem, expected, None)
            .map_err(|err| format!("client HTTPS : {err}"))?;
    let cancel = CancellationToken::new();
    let prepared = client
        .prepare_upload(
            protocol,
            &http.host,
            http.port,
            None,
            PrepareUploadRequestDtoV2 {
                info: me.register_dto(),
                files: files.clone(),
            },
            None,
            cancel.clone(),
        )
        .await
        .map_err(|err| match err {
            ClientError::StatusCode(err) => match err.status {
                401 => "L’appareil demande un code PIN (pas encore pris en charge)".to_string(),
                403 => "Refusé par le destinataire".to_string(),
                409 => "Le destinataire est occupé par un autre transfert".to_string(),
                429 => "Trop de demandes, réessayez dans un moment".to_string(),
                status => format!("Le destinataire a répondu {status}"),
            },
            other => format!("Impossible de joindre l’appareil : {other}"),
        })?;
    let Some(response) = prepared.response else {
        return Err("Le destinataire n’a accepté aucun fichier".into());
    };
    let _ = events.send(Event::SendAccepted { transfer }).await;

    let total: u64 = response
        .files
        .keys()
        .filter_map(|id| files.get(id))
        .map(|f| f.size)
        .sum();
    let mut ids: Vec<&String> = response
        .files
        .keys()
        .filter(|id| files.contains_key(*id))
        .collect();
    ids.sort_by_key(|id| &files[*id].file_name);
    let mut sent = 0u64;
    for id in ids {
        let path = sources.remove(id).expect("every offered file has a source");
        let body = upload_body(FileContent::Path(path), {
            let events = events.clone();
            let base = sent;
            let mut last = base;
            move |bytes| {
                // About a hundred updates per transfer at most.
                let now = base + bytes;
                if now - last > total / 100 {
                    last = now;
                    let _ = events.try_send(Event::SendProgress {
                        transfer,
                        sent: now,
                        total,
                    });
                }
            }
        });
        client
            .upload(
                protocol,
                &http.host,
                http.port,
                None,
                &response.session_id,
                id,
                &response.files[id],
                body,
                cancel.clone(),
            )
            .await
            .map_err(|err| format!("Échec de l’envoi de {} : {err}", files[id].file_name))?;
        sent += files[id].size;
        let _ = events
            .send(Event::SendProgress {
                transfer,
                sent,
                total,
            })
            .await;
    }
    Ok(())
}

/// A streaming request body that reports the bytes of this file sent so far.
fn upload_body(
    content: FileContent,
    mut progress: impl FnMut(u64) + Send + 'static,
) -> localsend::reqwest::Body {
    let mut sent = 0u64;
    let stream = content.into_stream().map(move |chunk| {
        let chunk = chunk?;
        sent += chunk.len() as u64;
        progress(sent);
        Ok::<Bytes, anyhow::Error>(chunk)
    });
    localsend::reqwest::Body::wrap_stream(stream)
}

/// Creates `dir/name`, or `dir/stem (1).ext` and so on, never replacing a
/// file. The sender's name is cleaned of path separators first.
fn create_unique(dir: &Path, file_name: &str) -> std::io::Result<PathBuf> {
    use localsend::util::filename::{Rules, sanitize_path};
    std::fs::create_dir_all(dir)?;
    let name = sanitize_path(file_name, Rules::current());
    // A sanitized path may still have folders: keep only the file name, so
    // nothing lands outside the download folder.
    let name = Path::new(&name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty() && n != "." && n != "..")
        .unwrap_or_else(|| "fichier".to_string());
    let (stem, extension) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), format!(".{ext}")),
        _ => (name.clone(), String::new()),
    };
    let mut path = dir.join(&name);
    let mut i = 0;
    loop {
        match std::fs::File::create_new(&path) {
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                i += 1;
                path = dir.join(format!("{stem} ({i}){extension}"));
            }
            result => return result.map(|_| path),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::create_unique;

    #[test]
    fn received_names_stay_in_the_download_folder() {
        let dir = std::env::temp_dir().join(format!("hulotte-ls-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for evil in ["../../etc/passwd", "/tmp/x", "a/../../b.txt", "..", ""] {
            let path = create_unique(&dir, evil).unwrap();
            assert_eq!(
                path.parent().unwrap(),
                dir,
                "{evil:?} escaped to {}",
                path.display()
            );
        }
        let first = create_unique(&dir, "photo.jpg").unwrap();
        let second = create_unique(&dir, "photo.jpg").unwrap();
        assert_eq!(first.file_name().unwrap(), "photo.jpg");
        assert_eq!(second.file_name().unwrap(), "photo (1).jpg");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
