//! Several backends behind one [`Handle`]: AirDrop and LocalSend side by side.
//!
//! Each part runs on its own thread, as [`crate::spawn`] starts it. The
//! multiplexer routes commands to the part that owns the peer or the
//! request, and renumbers incoming requests so that ids from two parts
//! never collide in the UI.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use crate::{Backend, Channels, Command, Event, Handle, PeerId};

#[derive(Default)]
pub struct Multi {
    parts: Vec<Handle>,
}

impl Multi {
    pub fn new() -> Self {
        Multi::default()
    }

    /// Starts `backend` on its own thread and adds it.
    pub fn add<B: Backend>(&mut self, backend: B) -> std::io::Result<()> {
        self.parts.push(crate::spawn(backend)?);
        Ok(())
    }
}

#[derive(Default)]
struct Routes {
    peers: HashMap<PeerId, usize>,
    /// Global request id → (part, the part's own id).
    incoming: HashMap<u64, (usize, u64)>,
    /// (part, the part's own id) → global request id.
    incoming_back: HashMap<(usize, u64), u64>,
    next_incoming: u64,
}

impl Routes {
    fn global(&mut self, part: usize, local: u64) -> u64 {
        if let Some(&global) = self.incoming_back.get(&(part, local)) {
            return global;
        }
        self.next_incoming += 1;
        let global = self.next_incoming;
        self.incoming.insert(global, (part, local));
        self.incoming_back.insert((part, local), global);
        global
    }

    fn forget(&mut self, global: u64) {
        if let Some(key) = self.incoming.remove(&global) {
            self.incoming_back.remove(&key);
        }
    }

    /// Rewrites a part's event into the UI's numbering.
    fn translate(&mut self, part: usize, event: Event) -> Event {
        match event {
            Event::PeerFound(peer) => {
                self.peers.insert(peer.id.clone(), part);
                Event::PeerFound(peer)
            }
            Event::PeerLost(id) => {
                self.peers.remove(&id);
                Event::PeerLost(id)
            }
            Event::Incoming(mut request) => {
                request.id = self.global(part, request.id);
                Event::Incoming(request)
            }
            Event::IncomingWithdrawn { id } => {
                let id = self.global(part, id);
                self.forget(id);
                Event::IncomingWithdrawn { id }
            }
            Event::ReceiveProgress {
                id,
                received,
                total,
            } => Event::ReceiveProgress {
                id: self.global(part, id),
                received,
                total,
            },
            Event::Received { id, paths } => {
                let id = self.global(part, id);
                self.forget(id);
                Event::Received { id, paths }
            }
            Event::ReceivedUrls { id, urls } => {
                let id = self.global(part, id);
                self.forget(id);
                Event::ReceivedUrls { id, urls }
            }
            Event::ReceiveFailed { id, reason } => {
                let id = self.global(part, id);
                self.forget(id);
                Event::ReceiveFailed { id, reason }
            }
            other => other,
        }
    }
}

impl Backend for Multi {
    async fn run(self, channels: Channels) {
        let Channels { commands, events } = channels;
        let routes = Arc::new(Mutex::new(Routes::default()));

        let mut forwarders = Vec::new();
        for (index, part) in self.parts.iter().enumerate() {
            let part_events = part.events.clone();
            let events = events.clone();
            let routes = routes.clone();
            forwarders.push(tokio::spawn(async move {
                while let Ok(event) = part_events.recv().await {
                    crate::debug!("événement (moteur {index}) : {event:?}");
                    let event = routes.lock().unwrap().translate(index, event);
                    if events.send(event).await.is_err() {
                        break;
                    }
                }
            }));
        }

        loop {
            let command = commands.recv().await.unwrap_or(Command::Shutdown);
            crate::debug!("commande : {command:?}");
            match command {
                Command::SetVisible(visible) => {
                    for part in &self.parts {
                        let _ = part.send(Command::SetVisible(visible));
                    }
                }
                Command::Answer { id, accept } => {
                    let route = {
                        let mut routes = routes.lock().unwrap();
                        let route = routes.incoming.get(&id).copied();
                        if !accept {
                            routes.forget(id);
                        }
                        route
                    };
                    if let Some((part, local)) = route {
                        let _ = self.parts[part].send(Command::Answer { id: local, accept });
                    }
                }
                Command::Send {
                    transfer,
                    peer,
                    paths,
                } => {
                    let part = routes.lock().unwrap().peers.get(&peer).copied();
                    match part {
                        Some(part) => {
                            let _ = self.parts[part].send(Command::Send {
                                transfer,
                                peer,
                                paths,
                            });
                        }
                        None => {
                            let _ = events.try_send(Event::SendFailed {
                                transfer,
                                reason: "L’appareil n’est plus à portée".into(),
                            });
                        }
                    }
                }
                Command::Shutdown => {
                    for part in &self.parts {
                        let _ = part.send(Command::Shutdown);
                    }
                    // Each part's last events arrive before its channel closes.
                    for forwarder in forwarders {
                        let _ = forwarder.await;
                    }
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::{FakeBackend, Timing};
    use crate::{RadioState, Transport};
    use std::time::Duration;

    fn quick() -> Timing {
        Timing {
            radio_up: Duration::from_millis(5),
            iphone_appears: Duration::from_millis(5),
            macbook_appears: Duration::from_millis(5),
            offer_after: Duration::from_millis(5),
            ask_timeout: Duration::from_secs(5),
            answer_delay: Duration::from_millis(5),
            progress_step: Duration::from_millis(1),
        }
    }

    /// Two simulated backends both number their offer 1: the UI must see two
    /// different ids, and each answer must reach the right part.
    #[test]
    fn requests_from_two_parts_get_distinct_ids() {
        let dir_a = std::env::temp_dir().join(format!("hulotte-multi-a-{}", std::process::id()));
        let dir_b = std::env::temp_dir().join(format!("hulotte-multi-b-{}", std::process::id()));
        let mut multi = Multi::new();
        multi
            .add(FakeBackend::new(&dir_a).with_timing(quick()))
            .unwrap();
        multi
            .add(FakeBackend::new(&dir_b).with_timing(quick()))
            .unwrap();
        let handle = crate::spawn(multi).unwrap();
        handle.send(Command::SetVisible(true)).unwrap();

        let mut offers = Vec::new();
        let mut up = 0;
        while offers.len() < 2 {
            match handle.events.recv_blocking().unwrap() {
                Event::Incoming(request) => offers.push(request.id),
                Event::Radio {
                    transport: Transport::AirDrop,
                    state: RadioState::Up,
                    ..
                } => up += 1,
                _ => {}
            }
        }
        assert_eq!(up, 2);
        assert_ne!(offers[0], offers[1]);

        for &id in &offers {
            handle.send(Command::Answer { id, accept: true }).unwrap();
        }
        let mut received = Vec::new();
        while received.len() < 2 {
            if let Event::Received { id, paths } = handle.events.recv_blocking().unwrap() {
                assert_eq!(paths.len(), 2);
                received.push(id);
            }
        }
        received.sort();
        offers.sort();
        assert_eq!(received, offers);
        handle.send(Command::Shutdown).unwrap();
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }
}
