//! A simulated owly, to build the UI without a Wi-Fi card.
//!
//! Once visible, the radio comes up, an iPhone and a MacBook appear, and the
//! iPhone offers two files. Accepted files really land in the download
//! folder. The MacBook declines whatever it is sent, to show that path; the
//! iPhone accepts. An unanswered offer is withdrawn after 15 s, as owly's
//! receiver does (SPEC ASK-2).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use crate::{
    Backend, Channels, Command, Event, IncomingRequest, OfferedFile, Peer, PeerId, RadioState,
    Transport,
};

const IPHONE: &str = "fake-iphone";
const MACBOOK: &str = "fake-macbook";
const PROGRESS_STEPS: u64 = 10;

/// How long each simulated step takes.
#[derive(Debug, Clone)]
pub struct Timing {
    pub radio_up: Duration,
    pub iphone_appears: Duration,
    pub macbook_appears: Duration,
    pub offer_after: Duration,
    pub ask_timeout: Duration,
    pub answer_delay: Duration,
    pub progress_step: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            radio_up: Duration::from_millis(1500),
            iphone_appears: Duration::from_secs(1),
            macbook_appears: Duration::from_secs(2),
            offer_after: Duration::from_secs(4),
            ask_timeout: Duration::from_secs(15),
            answer_delay: Duration::from_secs(2),
            progress_step: Duration::from_millis(300),
        }
    }
}

pub struct FakeBackend {
    download_dir: PathBuf,
    timing: Timing,
}

impl FakeBackend {
    pub fn new(download_dir: impl Into<PathBuf>) -> Self {
        FakeBackend {
            download_dir: download_dir.into(),
            timing: Timing::default(),
        }
    }

    pub fn with_timing(mut self, timing: Timing) -> Self {
        self.timing = timing;
        self
    }
}

/// What the tasks of one visible session share with the command loop.
#[derive(Default)]
struct Shared {
    peers: HashMap<PeerId, Peer>,
    /// Offers waiting for the user, by request id.
    pending: HashMap<u64, oneshot::Sender<bool>>,
}

type SharedRef = Arc<Mutex<Shared>>;

impl Backend for FakeBackend {
    async fn run(self, channels: Channels) {
        let Channels { commands, events } = channels;
        let shared = SharedRef::default();
        let mut session: Option<JoinHandle<()>> = None;
        let mut sends: HashMap<u64, JoinHandle<()>> = HashMap::new();

        loop {
            let command = commands.recv().await.unwrap_or(Command::Shutdown);
            sends.retain(|_, task| !task.is_finished());
            match command {
                Command::SetVisible(true) => {
                    if session.is_none() {
                        session = Some(tokio::spawn(visible_session(
                            events.clone(),
                            shared.clone(),
                            self.download_dir.clone(),
                            self.timing.clone(),
                        )));
                    }
                }
                Command::SetVisible(false) => {
                    if let Some(task) = session.take() {
                        go_dark(task, &mut sends, &events, &shared).await;
                    }
                }
                Command::Answer { id, accept } => {
                    let waiting = shared.lock().unwrap().pending.remove(&id);
                    if let Some(answer) = waiting {
                        let _ = answer.send(accept);
                    }
                }
                Command::Send {
                    transfer,
                    peer,
                    paths,
                } => {
                    let known = shared.lock().unwrap().peers.get(&peer).cloned();
                    match (session.is_some(), known) {
                        (true, Some(peer)) => {
                            let task = tokio::spawn(simulate_send(
                                events.clone(),
                                transfer,
                                peer,
                                paths,
                                self.timing.clone(),
                            ));
                            sends.insert(transfer, task);
                        }
                        (false, _) => emit(
                            &events,
                            Event::SendFailed {
                                transfer,
                                reason: "AirDrop est désactivé".into(),
                            },
                        ),
                        (true, None) => emit(
                            &events,
                            Event::SendFailed {
                                transfer,
                                reason: "L’appareil n’est plus à portée".into(),
                            },
                        ),
                    }
                }
                Command::Shutdown => {
                    if let Some(task) = session.take() {
                        go_dark(task, &mut sends, &events, &shared).await;
                    }
                    return;
                }
            }
        }
    }
}

fn emit(events: &async_channel::Sender<Event>, event: Event) {
    // The UI going away is the only failure, and then nobody is listening.
    let _ = events.try_send(event);
}

fn radio(events: &async_channel::Sender<Event>, state: RadioState, reason: &str) {
    emit(
        events,
        Event::Radio {
            transport: Transport::AirDrop,
            state,
            reason: reason.into(),
        },
    );
}

/// Takes the radio down: everything in flight ends, every peer is lost.
async fn go_dark(
    session: JoinHandle<()>,
    sends: &mut HashMap<u64, JoinHandle<()>>,
    events: &async_channel::Sender<Event>,
    shared: &SharedRef,
) {
    radio(events, RadioState::Stopping, "demandé par l’utilisateur");
    session.abort();
    for (transfer, task) in sends.drain() {
        task.abort();
        emit(
            events,
            Event::SendFailed {
                transfer,
                reason: "AirDrop a été désactivé".into(),
            },
        );
    }
    let (peers, pending) = {
        let mut shared = shared.lock().unwrap();
        let peers: Vec<PeerId> = shared.peers.drain().map(|(id, _)| id).collect();
        let pending: Vec<u64> = shared.pending.drain().map(|(id, _)| id).collect();
        (peers, pending)
    };
    for id in pending {
        emit(events, Event::IncomingWithdrawn { id });
    }
    for peer in peers {
        emit(events, Event::PeerLost(peer));
    }
    sleep(Duration::from_millis(300)).await;
    radio(events, RadioState::Idle, "demandé par l’utilisateur");
}

async fn visible_session(
    events: async_channel::Sender<Event>,
    shared: SharedRef,
    download_dir: PathBuf,
    timing: Timing,
) {
    radio(&events, RadioState::Starting, "demandé par l’utilisateur");
    sleep(timing.radio_up).await;
    radio(&events, RadioState::Up, "radio simulée");

    let iphone = Peer {
        id: PeerId(IPHONE.into()),
        transport: Transport::AirDrop,
        name: "iPhone (simulé)".into(),
        model: Some("iPhone".into()),
    };
    let macbook = Peer {
        id: PeerId(MACBOOK.into()),
        transport: Transport::AirDrop,
        name: "MacBook Air (simulé)".into(),
        model: Some("MacBook Air".into()),
    };
    sleep(timing.iphone_appears).await;
    appear(&events, &shared, iphone.clone());
    sleep(timing.macbook_appears).await;
    appear(&events, &shared, macbook);

    sleep(timing.offer_after).await;
    offer_files(&events, &shared, &iphone, &download_dir, &timing).await;
}

fn appear(events: &async_channel::Sender<Event>, shared: &SharedRef, peer: Peer) {
    shared
        .lock()
        .unwrap()
        .peers
        .insert(peer.id.clone(), peer.clone());
    emit(events, Event::PeerFound(peer));
}

/// The files the simulated iPhone sends: real content, so they open.
fn sample_files() -> Vec<(String, Vec<u8>)> {
    let note = "Bonjour !\n\nCe fichier vient de l’iPhone simulé de Hulotte.\n\
                Avec une carte Wi-Fi compatible, owly remplacera cette simulation.\n";
    let mut svg = String::from(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"640\" height=\"400\">\
         <rect width=\"640\" height=\"400\" fill=\"#3584e4\"/>",
    );
    for i in 0..12 {
        svg.push_str(&format!(
            "<circle cx=\"{}\" cy=\"{}\" r=\"{}\" fill=\"#ffffff\" fill-opacity=\"0.2\"/>",
            40 + i * 50,
            200 + ((i * 37) % 120) as i64 - 60,
            20 + (i * 7) % 40
        ));
    }
    svg.push_str(
        "<text x=\"320\" y=\"215\" font-size=\"40\" text-anchor=\"middle\" \
         fill=\"white\" font-family=\"sans-serif\">Hulotte</text></svg>\n",
    );
    vec![
        (
            "Bonjour depuis l’iPhone.txt".into(),
            note.as_bytes().to_vec(),
        ),
        ("Photo simulée.svg".into(), svg.into_bytes()),
    ]
}

async fn offer_files(
    events: &async_channel::Sender<Event>,
    shared: &SharedRef,
    from: &Peer,
    download_dir: &Path,
    timing: &Timing,
) {
    let id = 1;
    let files = sample_files();
    let request = IncomingRequest {
        id,
        transport: Transport::AirDrop,
        sender_name: from.name.clone(),
        sender_model: from.model.clone(),
        files: files
            .iter()
            .map(|(name, data)| OfferedFile {
                name: name.clone(),
                size: data.len() as u64,
            })
            .collect(),
    };
    let total = request.total_size();
    let (answer_tx, answer_rx) = oneshot::channel();
    shared.lock().unwrap().pending.insert(id, answer_tx);
    emit(events, Event::Incoming(request));

    let accepted = match tokio::time::timeout(timing.ask_timeout, answer_rx).await {
        Ok(Ok(accepted)) => accepted,
        // Timed out, or the radio went down (go_dark reports that one).
        Ok(Err(_)) => return,
        Err(_) => {
            shared.lock().unwrap().pending.remove(&id);
            emit(events, Event::IncomingWithdrawn { id });
            return;
        }
    };
    if !accepted {
        return;
    }

    for step in 1..=PROGRESS_STEPS {
        sleep(timing.progress_step).await;
        emit(
            events,
            Event::ReceiveProgress {
                id,
                received: total * step / PROGRESS_STEPS,
                total,
            },
        );
    }
    match write_received(download_dir, &files).await {
        Ok(paths) => emit(events, Event::Received { id, paths }),
        Err(err) => emit(
            events,
            Event::ReceiveFailed {
                id,
                reason: format!(
                    "Impossible d’écrire dans {} : {err}",
                    download_dir.display()
                ),
            },
        ),
    }
}

async fn write_received(dir: &Path, files: &[(String, Vec<u8>)]) -> std::io::Result<Vec<PathBuf>> {
    tokio::fs::create_dir_all(dir).await?;
    let mut paths = Vec::with_capacity(files.len());
    for (name, data) in files {
        let path = free_path(dir, name).await;
        tokio::fs::write(&path, data).await?;
        paths.push(path);
    }
    Ok(paths)
}

/// `dir/name`, or `dir/stem (2).ext` and so on if that is taken.
async fn free_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
        return candidate;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem, Some(ext)),
        _ => (name, None),
    };
    for n in 2.. {
        let name = match ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = dir.join(name);
        if !tokio::fs::try_exists(&candidate).await.unwrap_or(false) {
            return candidate;
        }
    }
    unreachable!("some name is free")
}

async fn simulate_send(
    events: async_channel::Sender<Event>,
    transfer: u64,
    peer: Peer,
    paths: Vec<PathBuf>,
    timing: Timing,
) {
    let mut total = 0;
    for path in &paths {
        match tokio::fs::metadata(path).await {
            Ok(meta) => total += meta.len(),
            Err(err) => {
                emit(
                    &events,
                    Event::SendFailed {
                        transfer,
                        reason: format!("{} : {err}", path.display()),
                    },
                );
                return;
            }
        }
    }
    sleep(timing.answer_delay).await;
    if peer.id.0 == MACBOOK {
        emit(
            &events,
            Event::SendFailed {
                transfer,
                reason: format!("{} a refusé", peer.name),
            },
        );
        return;
    }
    emit(&events, Event::SendAccepted { transfer });
    for step in 1..=PROGRESS_STEPS {
        sleep(timing.progress_step).await;
        emit(
            &events,
            Event::SendProgress {
                transfer,
                sent: total * step / PROGRESS_STEPS,
                total,
            },
        );
    }
    emit(&events, Event::SendDone { transfer });
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ui {
        commands: async_channel::Sender<Command>,
        events: async_channel::Receiver<Event>,
    }

    fn start(dir: &Path) -> Ui {
        let (command_tx, command_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        let backend = FakeBackend::new(dir);
        tokio::spawn(backend.run(Channels {
            commands: command_rx,
            events: event_tx,
        }));
        Ui {
            commands: command_tx,
            events: event_rx,
        }
    }

    impl Ui {
        fn send(&self, command: Command) {
            self.commands.try_send(command).unwrap();
        }

        /// Reads events until one matches, returning it.
        async fn until(&self, want: impl Fn(&Event) -> bool) -> Event {
            loop {
                let event = self.events.recv().await.expect("backend alive");
                if want(&event) {
                    return event;
                }
            }
        }
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("hulotte-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test(start_paused = true)]
    async fn accepted_offer_lands_in_the_download_dir() {
        let dir = temp_dir("accept");
        let ui = start(&dir);
        ui.send(Command::SetVisible(true));
        ui.until(|e| {
            matches!(
                e,
                Event::Radio {
                    state: RadioState::Up,
                    ..
                }
            )
        })
        .await;
        let Event::Incoming(request) = ui.until(|e| matches!(e, Event::Incoming(_))).await else {
            unreachable!()
        };
        assert_eq!(request.files.len(), 2);
        ui.send(Command::Answer {
            id: request.id,
            accept: true,
        });
        let Event::Received { paths, .. } = ui.until(|e| matches!(e, Event::Received { .. })).await
        else {
            unreachable!()
        };
        assert_eq!(paths.len(), 2);
        for (path, offered) in paths.iter().zip(&request.files) {
            assert_eq!(std::fs::metadata(path).unwrap().len(), offered.size);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_offer_is_withdrawn() {
        let dir = temp_dir("timeout");
        let ui = start(&dir);
        ui.send(Command::SetVisible(true));
        let Event::Incoming(request) = ui.until(|e| matches!(e, Event::Incoming(_))).await else {
            unreachable!()
        };
        let event = ui
            .until(|e| matches!(e, Event::IncomingWithdrawn { .. }))
            .await;
        assert_eq!(event, Event::IncomingWithdrawn { id: request.id });
        assert!(!dir.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn iphone_accepts_and_macbook_declines() {
        let dir = temp_dir("send");
        let file =
            std::env::temp_dir().join(format!("hulotte-test-payload-{}", std::process::id()));
        std::fs::write(&file, vec![0u8; 1000]).unwrap();
        let ui = start(&dir);
        ui.send(Command::SetVisible(true));
        ui.until(|e| matches!(e, Event::PeerFound(p) if p.id.0 == MACBOOK))
            .await;

        ui.send(Command::Send {
            transfer: 7,
            peer: PeerId(IPHONE.into()),
            paths: vec![file.clone()],
        });
        ui.until(|e| matches!(e, Event::SendAccepted { transfer: 7 }))
            .await;
        let last = ui
            .until(|e| matches!(e, Event::SendDone { .. } | Event::SendFailed { .. }))
            .await;
        assert_eq!(last, Event::SendDone { transfer: 7 });

        ui.send(Command::Send {
            transfer: 8,
            peer: PeerId(MACBOOK.into()),
            paths: vec![file.clone()],
        });
        let last = ui
            .until(|e| matches!(e, Event::SendDone { .. } | Event::SendFailed { .. }))
            .await;
        assert!(matches!(last, Event::SendFailed { transfer: 8, .. }));
        std::fs::remove_file(&file).unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn going_dark_loses_peers_and_withdraws_the_offer() {
        let dir = temp_dir("dark");
        let ui = start(&dir);
        ui.send(Command::SetVisible(true));
        ui.until(|e| matches!(e, Event::Incoming(_))).await;
        ui.send(Command::SetVisible(false));
        ui.until(|e| matches!(e, Event::IncomingWithdrawn { id: 1 }))
            .await;
        ui.until(|e| matches!(e, Event::PeerLost(_))).await;
        ui.until(|e| {
            matches!(
                e,
                Event::Radio {
                    state: RadioState::Idle,
                    ..
                }
            )
        })
        .await;

        ui.send(Command::Send {
            transfer: 1,
            peer: PeerId(IPHONE.into()),
            paths: vec![],
        });
        let event = ui.until(|e| matches!(e, Event::SendFailed { .. })).await;
        assert!(matches!(event, Event::SendFailed { transfer: 1, .. }));
    }
}
