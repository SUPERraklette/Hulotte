//! AirDrop, through owly's own libraries (github.com/t4t5/owly, v0.5.0):
//! owlyd's D-Bus API for the radio, `owly-airdrop` for the protocol.
//!
//! Visible means: owlyd lends us the radio (a lease, polkit lets the active
//! session), our receiver listens on the AWDL link and announces itself over
//! mDNS, a BLE advert wakes nearby Apple devices, and we look for receivers
//! both by mDNS and by `/Discover` at the radio's AWDL peers, as `owly
//! send` does: an iPhone's mDNS doesn't reach `awdl0`.

mod bluez;

use std::collections::HashMap;
use std::io;
use std::net::{Ipv6Addr, SocketAddrV6};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use owly_airdrop::driver::mdns::Mdns;
use owly_airdrop::driver::receiver::{Options, Receiver, ReceiverEvent, Request};
use owly_airdrop::driver::sender::{Event as SendEvent, Payload, Sender};
use owly_airdrop::driver::tls::Identity;
use owly_airdrop::proto::ble::Advert;
use owly_airdrop::proto::mdns::{self, BrowseEvent, RECEIVER_FLAGS, SUPPORTS_DVZIP, Service};
use owly_airdrop::proto::messages::Offer;
use owly_airdrop::proto::receiver::Config;
use owly_airdrop::proto::sender::{self, Outcome};
use owly_awdl::MacAddr;
use owlyd::api::{self, LinkInfo, RadioProxy};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{
    Backend, Channels, Command, Event, IncomingRequest, OfferedFile, Peer, PeerId, RadioState,
    Transport,
};

/// Apple's receivers listen here, and an AWDL peer is tried here (DISC-5).
const AIRDROP_PORT: u16 = 8770;
/// Where we receive: the port owly's docs open on `awdl0` (NET-4).
pub const RECEIVE_PORT: u16 = crate::AIRDROP_RECEIVE_PORT;
/// The TXT flags owly's receiver announces (MDNS-4).
const ANNOUNCED_FLAGS: u32 = 0x089;
/// Peer ids of this backend start with this.
const PEER_PREFIX: &str = "airdrop:";
/// How often the radio's AWDL peers are asked who they are.
const KNOCK_EVERY: Duration = Duration::from_secs(3);

#[derive(Debug, Clone)]
pub struct OwlyConfig {
    /// The name iPhones and Macs show for this machine.
    pub alias: String,
    pub download_dir: PathBuf,
    /// Where the receiver's TLS identity is kept.
    pub state_dir: PathBuf,
}

pub struct OwlyBackend {
    config: OwlyConfig,
}

impl OwlyBackend {
    pub fn new(config: OwlyConfig) -> Self {
        OwlyBackend { config }
    }
}

/// A receiver we can send to.
#[derive(Debug, Clone)]
struct Listed {
    instance: String,
    name: String,
    addr: SocketAddrV6,
    flags: u32,
}

/// What the tasks of a visible session tell the loop.
enum Internal {
    Listed(Listed),
    Lost(String),
    Receiver(Box<ReceiverEvent>),
    RadioDown(String),
}

/// A visible session.
struct Running {
    radio: RadioProxy<'static>,
    /// Ours to give back; None when we share a radio someone else holds
    /// (`owly radio up` in a terminal).
    lease: Option<u64>,
    sender: Arc<Sender>,
    tasks: Vec<JoinHandle<()>>,
    // Dropped with the session: the mDNS announcement and the BLE advert end.
    _registration: owly_airdrop::driver::mdns::Registration,
    _advert: Option<bluez::Registration>,
}

struct State {
    config: OwlyConfig,
    events: async_channel::Sender<Event>,
    internal_tx: mpsc::UnboundedSender<Internal>,
    running: Option<Running>,
    /// By instance: an mDNS service ID, or an AWDL address.
    peers: HashMap<String, Listed>,
    requests: HashMap<u64, Request>,
}

impl Backend for OwlyBackend {
    async fn run(self, channels: Channels) {
        // rustls needs a crypto provider chosen; ring is owly's (and
        // LocalSend's), deprecated in rustls only for lacking post-quantum
        // key exchange, which AirDrop peers don't offer anyway.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let Channels { commands, events } = channels;
        let (internal_tx, mut internal_rx) = mpsc::unbounded_channel();
        let mut state = State {
            config: self.config,
            events,
            internal_tx,
            running: None,
            peers: HashMap::new(),
            requests: HashMap::new(),
        };
        loop {
            tokio::select! {
                command = commands.recv() => match command.unwrap_or(Command::Shutdown) {
                    Command::Shutdown => {
                        state.go_dark("arrêt de Hulotte").await;
                        return;
                    }
                    Command::SetVisible(true) => state.go_visible().await,
                    Command::SetVisible(false) => state.go_dark("demandé par l’utilisateur").await,
                    Command::Answer { id, accept } => state.answer(id, accept),
                    Command::Send { transfer, peer, paths } => state.send(transfer, &peer, paths),
                },
                Some(internal) = internal_rx.recv() => state.internal(internal).await,
            }
        }
    }
}

/// Why owlyd said no, in words for the user.
fn radio_error(e: &zbus::Error) -> String {
    match api::api_error(e) {
        Some((_, message)) => message,
        None if api::unreachable(e) => {
            "owlyd est injoignable : owly est-il installé ? (voir le Diagnostic)".to_string()
        }
        None => e.to_string(),
    }
}

fn random_hex(bytes: usize) -> io::Result<String> {
    use std::io::Read;
    let mut buf = vec![0u8; bytes];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut buf)?;
    Ok(buf.iter().map(|b| format!("{b:02x}")).collect())
}

fn random_tag() -> io::Result<[u8; 3]> {
    use std::io::Read;
    let mut tag = [0u8; 3];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut tag)?;
    Ok(tag)
}

impl State {
    fn emit(&self, event: Event) {
        let _ = self.events.try_send(event);
    }

    fn radio(&self, state: RadioState, reason: &str) {
        self.emit(Event::Radio {
            transport: Transport::AirDrop,
            state,
            reason: reason.into(),
        });
    }

    async fn go_visible(&mut self) {
        if self.running.is_some() {
            return;
        }
        self.radio(RadioState::Starting, "demandé par l’utilisateur");
        match self.start().await {
            Ok(running) => {
                self.running = Some(running);
                self.radio(RadioState::Up, "radio AWDL prête");
            }
            Err(reason) => self.radio(RadioState::Idle, &reason),
        }
    }

    async fn start(&mut self) -> Result<Running, String> {
        let conn = api::connect(None).await.map_err(|e| radio_error(&e))?;
        let radio = api::radio(&conn).await.map_err(|e| radio_error(&e))?;
        let mut states = radio
            .receive_radio_state()
            .await
            .map_err(|e| radio_error(&e))?;
        crate::debug!("owly : demande de la radio à owlyd (Acquire)");
        let (lease, watched, link) = match radio.acquire(0).await {
            Ok((lease, link)) => {
                crate::debug!("owly : radio obtenue, bail {lease}, lien {link:?}");
                (Some(lease), lease, link)
            }
            // Someone already holds it, such as `owly radio up`: share it.
            Err(e) if api::api_error(&e).is_some_and(|(name, _)| name == "Busy") => {
                crate::debug!("owly : radio déjà prise ({e}), on la partage");
                let link = radio.link().await.map_err(|e| radio_error(&e))?;
                let held = radio.lease().await.unwrap_or(0);
                crate::debug!("owly : bail {held} d’un autre programme, lien {link:?}");
                (None, held, link)
            }
            Err(e) => {
                crate::debug!("owly : Acquire refusé : {e:?}");
                return Err(radio_error(&e));
            }
        };

        // From here on, the radio may be ours: give it back if anything fails.
        let started = self.start_on_link(&radio, &link).await;
        let (sender, mut tasks, registration, advert) = match started {
            Ok(parts) => parts,
            Err(reason) => {
                crate::debug!("owly : échec au démarrage : {reason}");
                if let Some(lease) = lease {
                    let _ = radio.release(lease).await;
                }
                return Err(reason);
            }
        };

        let internal = self.internal_tx.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(signal) = states.next().await {
                let Ok(args) = signal.args() else { continue };
                crate::debug!(
                    "owly : StateChanged bail {} → {} ({})",
                    args.lease,
                    args.state,
                    args.reason
                );
                if args.lease == watched && args.state == "idle" {
                    let _ = internal.send(Internal::RadioDown(args.reason.to_string()));
                    break;
                }
            }
        }));

        Ok(Running {
            radio,
            lease,
            sender,
            tasks,
            _registration: registration,
            _advert: advert,
        })
    }

    #[allow(clippy::type_complexity)]
    async fn start_on_link(
        &mut self,
        radio: &RadioProxy<'static>,
        link: &HashMap<String, zbus::zvariant::OwnedValue>,
    ) -> Result<
        (
            Arc<Sender>,
            Vec<JoinHandle<()>>,
            owly_airdrop::driver::mdns::Registration,
            Option<bluez::Registration>,
        ),
        String,
    > {
        let link = LinkInfo::from_dict(link).ok_or("owlyd n’a pas dit quel lien est prêt")?;
        let addr: Ipv6Addr = link
            .address
            .split('%')
            .next()
            .unwrap_or_default()
            .parse()
            .map_err(|_| format!("adresse du lien illisible : {}", link.address))?;
        let index = link.index;
        crate::debug!(
            "owly : lien {} (index {index}), adresse {addr}, MAC {}, annonce {:?}",
            link.interface,
            link.mac,
            link.announce
        );
        let burst = link.announce.map(|a| mdns::Burst {
            count: a.count,
            interval: a.interval,
            pause: a.pause,
        });

        // The receiver, and its announcement.
        let identity = Identity::load_or_generate(&self.config.state_dir).map_err(|e| {
            format!(
                "identité AirDrop dans {} : {e}",
                self.config.state_dir.display()
            )
        })?;
        let mut config = Config::new(self.config.alias.clone());
        config.model_name = "Linux".into();
        std::fs::create_dir_all(&self.config.download_dir).map_err(|e| {
            format!(
                "dossier de réception {} : {e}",
                self.config.download_dir.display()
            )
        })?;
        let (receiver, mut receiver_events) = Receiver::bind(
            SocketAddrV6::new(addr, RECEIVE_PORT, 0, index),
            &identity,
            Options::new(config, self.config.download_dir.clone()),
        )
        .await
        .map_err(|e| format!("le récepteur ne démarre pas sur le port {RECEIVE_PORT} : {e}"))?;
        crate::debug!("owly : récepteur à l’écoute sur [{addr}%{index}]:{RECEIVE_PORT}");
        let mut tasks = vec![tokio::spawn(receiver.run())];
        let internal = self.internal_tx.clone();
        tasks.push(tokio::spawn(async move {
            while let Some(event) = receiver_events.recv().await {
                let _ = internal.send(Internal::Receiver(Box::new(event)));
            }
        }));

        let service_id = random_hex(6).map_err(|e| e.to_string())?;
        let registration = Mdns::new(index)
            .with_burst(burst)
            .register(Service {
                instance: service_id.clone(),
                host: format!("hulotte-{service_id}"),
                port: RECEIVE_PORT,
                addr,
                flags: ANNOUNCED_FLAGS,
            })
            .await
            .map_err(|e| format!("annonce mDNS : {e}"))?;
        crate::debug!(
            "owly : annoncé en mDNS comme {service_id} ({:?})",
            self.config.alias
        );

        // BLE-1: wakes Apple devices nearby, so they answer /Discover.
        let advert = match async {
            bluez::BluezAdvertiser::new()
                .await?
                .advertise(Advert::anonymous(random_tag()?))
                .await
        }
        .await
        {
            Ok(guard) => {
                crate::debug!("owly : annonce Bluetooth (BLE) active");
                Some(guard)
            }
            Err(e) => {
                crate::debug!("owly : pas d’annonce Bluetooth : {e}");
                self.emit(Event::Error(format!(
                    "AirDrop sans Bluetooth ({e}) : un iPhone en veille ne verra pas Hulotte"
                )));
                None
            }
        };

        let sender = Arc::new(
            Sender::new(sender::Config::new(self.config.alias.clone(), service_id))
                .map_err(|e| format!("émetteur AirDrop : {e}"))?,
        );

        // Finding receivers: mDNS…
        let browse = Mdns::new(index)
            .browse()
            .await
            .map_err(|e| format!("recherche mDNS : {e}"))?;
        tasks.push(tokio::spawn(browse_mdns(
            browse,
            sender.clone(),
            index,
            self.internal_tx.clone(),
        )));
        // …and the radio's AWDL peers, which is how iPhones turn up.
        tasks.push(tokio::spawn(knock_peers(
            radio.clone(),
            sender.clone(),
            index,
            self.internal_tx.clone(),
        )));

        Ok((sender, tasks, registration, advert))
    }

    async fn go_dark(&mut self, reason: &str) {
        let Some(running) = self.running.take() else {
            return;
        };
        self.radio(RadioState::Stopping, reason);
        for task in &running.tasks {
            task.abort();
        }
        if let Some(lease) = running.lease {
            crate::debug!("owly : rend la radio (bail {lease})");
            let _ = running.radio.release(lease).await;
        }
        drop(running);
        self.after_dark(reason);
    }

    /// What is left to say once the radio is gone.
    fn after_dark(&mut self, reason: &str) {
        let requests: Vec<(u64, Request)> = self.requests.drain().collect();
        for (id, request) in requests {
            request.decline();
            self.emit(Event::IncomingWithdrawn { id });
        }
        let peers: Vec<String> = self.peers.drain().map(|(instance, _)| instance).collect();
        for instance in peers {
            self.emit(Event::PeerLost(PeerId(format!("{PEER_PREFIX}{instance}"))));
        }
        self.radio(RadioState::Idle, reason);
    }

    async fn internal(&mut self, internal: Internal) {
        match internal {
            Internal::Listed(listed) => self.listed(listed),
            Internal::Lost(instance) => {
                if self.peers.remove(&instance).is_some() {
                    self.emit(Event::PeerLost(PeerId(format!("{PEER_PREFIX}{instance}"))));
                }
            }
            Internal::Receiver(event) => self.receiver_event(*event),
            Internal::RadioDown(reason) => {
                // owlyd ended the lease: the link was lost, or Wi-Fi taken back.
                if let Some(running) = self.running.take() {
                    for task in &running.tasks {
                        task.abort();
                    }
                    drop(running);
                    self.after_dark(&format!("la radio s’est arrêtée : {reason}"));
                }
            }
        }
    }

    fn listed(&mut self, listed: Listed) {
        crate::debug!("owly : récepteur trouvé : {listed:?}");
        // The same device can answer by mDNS and as an AWDL peer: list it once.
        if self
            .peers
            .values()
            .any(|p| p.name == listed.name && p.instance != listed.instance)
        {
            return;
        }
        let known = self.peers.insert(listed.instance.clone(), listed.clone());
        if known.is_some_and(|k| k.name == listed.name) {
            return; // Same device, maybe a new address: nothing to show.
        }
        self.emit(Event::PeerFound(Peer {
            id: PeerId(format!("{PEER_PREFIX}{}", listed.instance)),
            transport: Transport::AirDrop,
            name: listed.name,
            model: None,
        }));
    }

    fn receiver_event(&mut self, event: ReceiverEvent) {
        crate::debug!("owly : récepteur : {event:?}");
        match event {
            ReceiverEvent::Discovered { .. } => {}
            ReceiverEvent::Request(request) => {
                let files = match &request.ask.offer {
                    Offer::Files(files) => files
                        .iter()
                        .map(|f| OfferedFile {
                            name: f.name.clone(),
                            size: f.size.unwrap_or(0),
                        })
                        .collect(),
                    Offer::Urls(urls) => urls
                        .iter()
                        .map(|u| OfferedFile {
                            name: u.clone(),
                            size: 0,
                        })
                        .collect(),
                };
                let model = request.ask.sender_model_name.clone();
                let incoming = IncomingRequest {
                    id: request.id,
                    transport: Transport::AirDrop,
                    sender_name: request.ask.sender_computer_name.clone(),
                    sender_model: (!model.is_empty()).then_some(model),
                    files,
                };
                self.requests.insert(request.id, request);
                self.emit(Event::Incoming(incoming));
            }
            ReceiverEvent::Withdrawn { id } => {
                self.requests.remove(&id);
                self.emit(Event::IncomingWithdrawn { id });
            }
            ReceiverEvent::Urls { id, urls } => self.emit(Event::ReceivedUrls { id, urls }),
            ReceiverEvent::Received { id, paths } => self.emit(Event::Received { id, paths }),
            ReceiverEvent::Failed { id, reason } => self.emit(Event::ReceiveFailed { id, reason }),
        }
    }

    fn answer(&mut self, id: u64, accept: bool) {
        if let Some(request) = self.requests.remove(&id) {
            if accept {
                request.accept();
            } else {
                request.decline();
            }
        }
    }

    fn send(&mut self, transfer: u64, peer: &PeerId, paths: Vec<PathBuf>) {
        let fail = |reason: &str| Event::SendFailed {
            transfer,
            reason: reason.into(),
        };
        let Some(running) = &self.running else {
            self.emit(fail("AirDrop est désactivé"));
            return;
        };
        let Some(target) = peer
            .0
            .strip_prefix(PEER_PREFIX)
            .and_then(|instance| self.peers.get(instance))
            .cloned()
        else {
            self.emit(fail("L’appareil n’est plus à portée"));
            return;
        };
        let paths: Vec<PathBuf> = match paths.iter().map(std::path::absolute).collect() {
            Ok(paths) => paths,
            Err(e) => {
                self.emit(fail(&e.to_string()));
                return;
            }
        };
        let sender = running.sender.clone();
        let events = self.events.clone();
        tokio::spawn(async move {
            let (progress_tx, mut progress_rx) = mpsc::unbounded_channel();
            let forward = {
                let events = events.clone();
                tokio::spawn(async move {
                    while let Some(event) = progress_rx.recv().await {
                        let event = match event {
                            SendEvent::Accepted => Event::SendAccepted { transfer },
                            SendEvent::Progress(p) => Event::SendProgress {
                                transfer,
                                sent: p.sent,
                                total: p.total,
                            },
                        };
                        let _ = events.send(event).await;
                    }
                })
            };
            crate::debug!(
                "owly : envoi {transfer} à {:?} ({}) : {paths:?}",
                target.name,
                target.addr
            );
            let outcome = sender
                .send(
                    target.addr,
                    &Payload::Files(paths),
                    target.flags,
                    Some(progress_tx),
                )
                .await;
            crate::debug!("owly : envoi {transfer} terminé : {outcome:?}");
            let _ = forward.await;
            let event = match outcome {
                Ok(Outcome::Delivered) => Event::SendDone { transfer },
                Ok(Outcome::Declined) => Event::SendFailed {
                    transfer,
                    reason: format!("{} a refusé, ou n’a pas répondu à temps", target.name),
                },
                Ok(Outcome::Failed(reason)) => Event::SendFailed { transfer, reason },
                Err(e) => Event::SendFailed {
                    transfer,
                    reason: format!("Échec de l’envoi : {e}"),
                },
            };
            let _ = events.send(event).await;
        });
    }
}

/// Lists each receiver mDNS finds that answers `/Discover` with its name
/// (DISC-1).
async fn browse_mdns(
    mut browse: owly_airdrop::driver::mdns::Browse,
    sender: Arc<Sender>,
    index: u32,
    internal: mpsc::UnboundedSender<Internal>,
) {
    while let Some(event) = browse.events.recv().await {
        match event {
            BrowseEvent::Found(found) => {
                let addr = SocketAddrV6::new(found.addr, found.port, 0, index);
                crate::debug!("owly : mDNS a trouvé {found:?}, /Discover…");
                let answer =
                    tokio::time::timeout(Duration::from_secs(5), sender.discover(addr)).await;
                crate::debug!("owly : /Discover {addr} → {answer:?}");
                if let Ok(Ok(Some(receiver))) = answer {
                    let _ = internal.send(Internal::Listed(Listed {
                        instance: found.instance,
                        name: receiver.computer_name,
                        addr,
                        flags: found.flags,
                    }));
                }
            }
            BrowseEvent::Lost(instance) => {
                crate::debug!("owly : mDNS a perdu {instance}");
                let _ = internal.send(Internal::Lost(instance));
            }
        }
    }
}

/// Asks each of the radio's AWDL peers who it is, again and again: peers
/// come and go, and an iPhone opens its port only once our BLE advert woke
/// it (DISC-5).
async fn knock_peers(
    radio: RadioProxy<'static>,
    sender: Arc<Sender>,
    index: u32,
    internal: mpsc::UnboundedSender<Internal>,
) {
    let mut answered = std::collections::HashSet::new();
    loop {
        let peers = radio.peers().await.unwrap_or_default();
        let macs: Vec<MacAddr> = peers
            .iter()
            .filter_map(|p| p.get("mac")?.downcast_ref::<String>().ok()?.parse().ok())
            .collect();
        crate::debug!("owly : pairs AWDL : {macs:?}");
        for mac in macs {
            if answered.contains(&mac) {
                continue;
            }
            let addr = SocketAddrV6::new(mac.link_local(), AIRDROP_PORT, 0, index);
            let answer = tokio::time::timeout(Duration::from_secs(3), sender.discover(addr)).await;
            crate::debug!("owly : /Discover pair AWDL {mac} ({addr}) → {answer:?}");
            let Ok(Ok(Some(receiver))) = answer else {
                continue;
            };
            answered.insert(mac);
            let _ = internal.send(Internal::Listed(Listed {
                instance: mac.to_string(),
                name: receiver.computer_name,
                addr,
                // UP-1b: no TXT to say, and Apple receivers take DVZip.
                flags: RECEIVER_FLAGS | SUPPORTS_DVZIP,
            }));
        }
        tokio::time::sleep(KNOCK_EVERY).await;
    }
}
