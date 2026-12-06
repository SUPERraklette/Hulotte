//! Runs Hulotte's LocalSend backend without the UI, to test it against other
//! LocalSend implementations.
//!
//!   cargo run -p hulotte-core --example localsend_peer -- ALIAS PORT DIR [FILE…]
//!
//! It becomes visible, accepts everything it is offered into DIR, prints
//! every event, and, when FILEs are given, sends them to the first device it
//! finds, then exits.

use std::path::PathBuf;
use std::time::Duration;

use hulotte_core::localsend::{LocalSendBackend, LocalSendConfig};
use hulotte_core::{Command, Event};

fn main() {
    let mut args = std::env::args().skip(1);
    let alias = args.next().expect("ALIAS");
    let port: u16 = args.next().expect("PORT").parse().expect("a port number");
    let dir = PathBuf::from(args.next().expect("DIR"));
    let files: Vec<PathBuf> = args.map(PathBuf::from).collect();

    let mut config = LocalSendConfig::new(alias, dir.join("received"), dir.join("identity"));
    config.port = port;
    let handle = hulotte_core::spawn(LocalSendBackend::new(config)).unwrap();
    handle.send(Command::SetVisible(true)).unwrap();

    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let mut sent = false;
    while std::time::Instant::now() < deadline {
        let Ok(event) = handle.events.recv_blocking() else {
            break;
        };
        println!("{event:?}");
        match event {
            Event::Incoming(request) => {
                handle
                    .send(Command::Answer {
                        id: request.id,
                        accept: true,
                    })
                    .unwrap();
            }
            Event::PeerFound(peer) if !files.is_empty() && !sent => {
                sent = true;
                handle
                    .send(Command::Send {
                        transfer: 1,
                        peer: peer.id,
                        paths: files.clone(),
                    })
                    .unwrap();
            }
            Event::SendDone { .. } | Event::SendFailed { .. } => break,
            _ => {}
        }
    }
    handle.send(Command::Shutdown).unwrap();
    std::thread::sleep(Duration::from_millis(500));
}
