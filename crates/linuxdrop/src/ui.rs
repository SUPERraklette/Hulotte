//! The window, and how backend events change it.
//!
//! Every string a peer sent (device names, models, file names) is shown as
//! plain text: rows have `use-markup` off, and the dialog body is not markup.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use linuxdrop_core::fake::FakeBackend;
use linuxdrop_core::{
    Command, Event, Handle, IncomingRequest, Peer, PeerId, RadioState, format_size,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum TransferKey {
    Send(u64),
    Receive(u64),
}

struct TransferRow {
    row: adw::ActionRow,
    bar: gtk::ProgressBar,
}

#[derive(Default)]
struct State {
    peers: HashMap<PeerId, (Peer, adw::ActionRow)>,
    transfers: HashMap<TransferKey, TransferRow>,
    /// Offers not answered yet, with their dialog if one is up.
    incoming: HashMap<u64, (IncomingRequest, Option<adw::AlertDialog>)>,
    /// Offers that were accepted, for the names in their rows.
    accepted: HashMap<u64, IncomingRequest>,
    /// Files given on the command line or by Nautilus, waiting for a device.
    pending_files: Vec<PathBuf>,
    next_transfer: u64,
}

pub struct Ui {
    app: adw::Application,
    window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    banner: adw::Banner,
    visible_row: adw::SwitchRow,
    peers_group: adw::PreferencesGroup,
    no_peers_row: adw::ActionRow,
    transfers_group: adw::PreferencesGroup,
    backend: Handle,
    /// Set while the code, not the user, moves the switch.
    syncing_switch: Cell<bool>,
    state: RefCell<State>,
}

impl Ui {
    pub fn new(app: &adw::Application) -> Rc<Self> {
        let download_dir =
            glib::user_special_dir(glib::UserDirectory::Downloads).unwrap_or_else(glib::home_dir);
        let backend = linuxdrop_core::spawn(FakeBackend::new(download_dir))
            .expect("start the AirDrop backend thread");

        let title = adw::WindowTitle::new("linuxDrop", "Simulation — owly n’est pas branché");
        let header = adw::HeaderBar::builder().title_widget(&title).build();

        let banner = adw::Banner::builder().button_label("Annuler").build();

        let visible_row = adw::SwitchRow::builder()
            .title("Recevoir et envoyer avec AirDrop")
            .subtitle("Désactivé")
            .build();
        let radio_group = adw::PreferencesGroup::builder()
            .description(
                "Sur l’iPhone ou le Mac, réglez AirDrop sur « Tout le monde pendant 10 minutes ».",
            )
            .build();
        radio_group.add(&visible_row);

        let no_peers_row = adw::ActionRow::builder()
            .title("Aucun appareil à proximité")
            .subtitle("Activez AirDrop, puis ouvrez le menu Partager sur l’iPhone")
            .build();
        no_peers_row.add_css_class("dim-label");
        let peers_group = adw::PreferencesGroup::builder()
            .title("Appareils à proximité")
            .build();
        peers_group.add(&no_peers_row);

        let transfers_group = adw::PreferencesGroup::builder()
            .title("Transferts")
            .visible(false)
            .build();

        let page = adw::PreferencesPage::new();
        page.add(&radio_group);
        page.add(&peers_group);
        page.add(&transfers_group);

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&page));

        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.add_top_bar(&banner);
        view.set_content(Some(&toasts));

        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("linuxDrop")
            .default_width(480)
            .default_height(640)
            .content(&view)
            .build();

        let ui = Rc::new(Ui {
            app: app.clone(),
            window,
            toasts,
            banner,
            visible_row,
            peers_group,
            no_peers_row,
            transfers_group,
            backend,
            syncing_switch: Cell::new(false),
            state: RefCell::default(),
        });
        ui.connect_signals();
        ui.listen();
        ui
    }

    pub fn present(&self) {
        self.window.present();
    }

    /// Files to send, from the command line or Nautilus: they wait for the
    /// user to pick a device. AirDrop comes on so devices show up.
    pub fn offer_files(&self, files: Vec<PathBuf>) {
        if files.is_empty() {
            return;
        }
        let count = files.len();
        self.state.borrow_mut().pending_files = files;
        self.banner.set_title(&format!(
            "{} prêt{} à envoyer : choisissez un appareil",
            plural(count, "fichier", "fichiers"),
            if count > 1 { "s" } else { "" }
        ));
        self.banner.set_revealed(true);
        self.visible_row.set_active(true);
    }

    fn connect_signals(self: &Rc<Self>) {
        let ui = Rc::downgrade(self);
        self.visible_row.connect_active_notify(move |row| {
            let Some(ui) = ui.upgrade() else { return };
            if !ui.syncing_switch.get() {
                ui.command(Command::SetVisible(row.is_active()));
            }
        });

        let ui = Rc::downgrade(self);
        self.banner.connect_button_clicked(move |banner| {
            if let Some(ui) = ui.upgrade() {
                ui.state.borrow_mut().pending_files.clear();
            }
            banner.set_revealed(false);
        });

        // Notification buttons: app.answer((id, accept)).
        let answer = gio::SimpleAction::new("answer", Some(&<(u64, bool)>::static_variant_type()));
        let ui = Rc::downgrade(self);
        answer.connect_activate(move |_, parameter| {
            let (Some(ui), Some((id, accept))) =
                (ui.upgrade(), parameter.and_then(|p| p.get::<(u64, bool)>()))
            else {
                return;
            };
            ui.answer(id, accept);
        });
        self.app.add_action(&answer);

        let ui = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(ui) = ui.upgrade() {
                let _ = ui.backend.send(Command::Shutdown);
            }
            glib::Propagation::Proceed
        });
    }

    /// Feeds backend events into the window, on the GTK main loop.
    fn listen(self: &Rc<Self>) {
        let ui = Rc::downgrade(self);
        let events = self.backend.events.clone();
        glib::spawn_future_local(async move {
            while let Ok(event) = events.recv().await {
                let Some(ui) = ui.upgrade() else { break };
                ui.handle(event);
            }
        });
    }

    fn command(&self, command: Command) {
        if let Err(err) = self.backend.send(command) {
            self.toast(&err.to_string());
        }
    }

    fn toast(&self, text: &str) {
        let toast = adw::Toast::new(text);
        toast.set_use_markup(false);
        self.toasts.add_toast(toast);
    }

    fn handle(self: &Rc<Self>, event: Event) {
        match event {
            Event::Radio { state, reason } => self.radio_changed(state, &reason),
            Event::PeerFound(peer) => self.peer_found(peer),
            Event::PeerLost(id) => self.peer_lost(&id),
            Event::Incoming(request) => self.incoming(request),
            Event::IncomingWithdrawn { id } => self.withdrawn(id),
            Event::ReceiveProgress {
                id,
                received,
                total,
            } => self.progress(TransferKey::Receive(id), received, total, "reçus"),
            Event::Received { id, paths } => self.received(id, paths),
            Event::ReceivedUrls { id, urls } => self.received_urls(id, urls),
            Event::ReceiveFailed { id, reason } => self.failed(TransferKey::Receive(id), &reason),
            Event::SendAccepted { transfer } => {
                self.set_status(TransferKey::Send(transfer), "Accepté, envoi en cours…")
            }
            Event::SendProgress {
                transfer,
                sent,
                total,
            } => self.progress(TransferKey::Send(transfer), sent, total, "envoyés"),
            Event::SendDone { transfer } => self.send_done(transfer),
            Event::SendFailed { transfer, reason } => {
                self.failed(TransferKey::Send(transfer), &reason)
            }
            Event::Error(message) => self.toast(&message),
        }
    }

    fn radio_changed(&self, state: RadioState, reason: &str) {
        let (subtitle, on) = match state {
            RadioState::Idle => ("Désactivé", false),
            RadioState::Starting => ("Démarrage de la radio…", true),
            RadioState::Up => ("Visible des appareils à proximité", true),
            RadioState::Stopping => ("Arrêt de la radio…", false),
        };
        self.visible_row.set_subtitle(subtitle);
        if self.visible_row.is_active() != on {
            // The radio went down on its own (link lost, lease ended…).
            self.syncing_switch.set(true);
            self.visible_row.set_active(on);
            self.syncing_switch.set(false);
            if state == RadioState::Idle {
                self.toast(&format!("AirDrop s’est arrêté : {reason}"));
            }
        }
    }

    fn peer_found(self: &Rc<Self>, peer: Peer) {
        if self.state.borrow().peers.contains_key(&peer.id) {
            return;
        }
        let row = adw::ActionRow::builder()
            .title(&peer.name)
            .use_markup(false)
            .build();
        if let Some(model) = &peer.model {
            row.set_subtitle(model);
        }
        row.add_prefix(&gtk::Image::from_icon_name(device_icon(
            peer.model.as_deref(),
        )));
        let button = gtk::Button::builder()
            .label("Envoyer…")
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("flat");
        let ui = Rc::downgrade(self);
        let id = peer.id.clone();
        button.connect_clicked(move |_| {
            if let Some(ui) = ui.upgrade() {
                ui.send_to(id.clone());
            }
        });
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));

        self.peers_group.add(&row);
        self.no_peers_row.set_visible(false);
        self.state
            .borrow_mut()
            .peers
            .insert(peer.id.clone(), (peer, row));
    }

    fn peer_lost(&self, id: &PeerId) {
        let mut state = self.state.borrow_mut();
        if let Some((_, row)) = state.peers.remove(id) {
            self.peers_group.remove(&row);
        }
        self.no_peers_row.set_visible(state.peers.is_empty());
    }

    /// Sends the waiting files to `peer`, or asks which files first.
    fn send_to(self: &Rc<Self>, peer: PeerId) {
        let files = std::mem::take(&mut self.state.borrow_mut().pending_files);
        if !files.is_empty() {
            self.banner.set_revealed(false);
            self.start_send(peer, files);
            return;
        }
        let dialog = gtk::FileDialog::builder()
            .title("Fichiers à envoyer")
            .accept_label("Envoyer")
            .build();
        let ui = Rc::downgrade(self);
        let window = self.window.clone();
        glib::spawn_future_local(async move {
            let Ok(model) = dialog.open_multiple_future(Some(&window)).await else {
                return; // Cancelled.
            };
            let files: Vec<PathBuf> = (0..model.n_items())
                .filter_map(|i| model.item(i).and_downcast::<gio::File>())
                .filter_map(|file| file.path())
                .collect();
            if let (Some(ui), false) = (ui.upgrade(), files.is_empty()) {
                ui.start_send(peer, files);
            }
        });
    }

    fn start_send(&self, peer: PeerId, paths: Vec<PathBuf>) {
        let (transfer, name) = {
            let mut state = self.state.borrow_mut();
            state.next_transfer += 1;
            let name = state
                .peers
                .get(&peer)
                .map(|(p, _)| p.name.clone())
                .unwrap_or_else(|| peer.to_string());
            (state.next_transfer, name)
        };
        let what = match paths.as_slice() {
            [one] => one
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            many => plural(many.len(), "fichier", "fichiers"),
        };
        self.add_transfer(
            TransferKey::Send(transfer),
            &format!("{what} → {name}"),
            "En attente de réponse…",
            "send-to-symbolic",
        );
        self.command(Command::Send {
            transfer,
            peer,
            paths,
        });
    }

    fn incoming(self: &Rc<Self>, request: IncomingRequest) {
        let id = request.id;
        let heading = format!(
            "{} veut vous envoyer {}",
            request.sender_name,
            plural(request.files.len(), "fichier", "fichiers")
        );
        let mut body: Vec<String> = request
            .files
            .iter()
            .map(|f| format!("• {} ({})", f.name, format_size(f.size)))
            .collect();
        body.push(String::new());
        body.push(format!("Total : {}", format_size(request.total_size())));

        let dialog = adw::AlertDialog::new(Some(&heading), Some(&body.join("\n")));
        dialog.set_heading_use_markup(false);
        dialog.set_body_use_markup(false);
        dialog.add_responses(&[("decline", "Refuser"), ("accept", "Accepter")]);
        dialog.set_response_appearance("accept", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("accept"));
        dialog.set_close_response("decline");
        let ui = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if let Some(ui) = ui.upgrade() {
                ui.answer(id, response == "accept");
            }
        });
        dialog.present(Some(&self.window));

        if !self.window.is_active() {
            let notification = gio::Notification::new(&heading);
            notification.set_body(Some(&body.join("\n")));
            notification.set_priority(gio::NotificationPriority::High);
            notification.add_button_with_target_value(
                "Refuser",
                "app.answer",
                Some(&(id, false).to_variant()),
            );
            notification.add_button_with_target_value(
                "Accepter",
                "app.answer",
                Some(&(id, true).to_variant()),
            );
            self.app
                .send_notification(Some(&incoming_notification(id)), &notification);
        }

        self.state
            .borrow_mut()
            .incoming
            .insert(id, (request, Some(dialog)));
    }

    /// The user answered, from the dialog or from the notification.
    fn answer(&self, id: u64, accept: bool) {
        let Some((request, dialog)) = self.state.borrow_mut().incoming.remove(&id) else {
            return; // Already answered, or withdrawn.
        };
        self.app.withdraw_notification(&incoming_notification(id));
        if let Some(dialog) = dialog {
            dialog.force_close();
        }
        self.command(Command::Answer { id, accept });
        if accept {
            self.add_transfer(
                TransferKey::Receive(id),
                &format!(
                    "{} ← {}",
                    plural(request.files.len(), "fichier", "fichiers"),
                    request.sender_name
                ),
                "Réception…",
                "folder-download-symbolic",
            );
            self.state.borrow_mut().accepted.insert(id, request);
        }
    }

    fn withdrawn(&self, id: u64) {
        let Some((request, dialog)) = self.state.borrow_mut().incoming.remove(&id) else {
            return;
        };
        self.app.withdraw_notification(&incoming_notification(id));
        if let Some(dialog) = dialog {
            dialog.force_close();
        }
        self.toast(&format!("{} a annulé l’envoi", request.sender_name));
    }

    fn received(&self, id: u64, paths: Vec<PathBuf>) {
        let sender = self
            .state
            .borrow_mut()
            .accepted
            .remove(&id)
            .map(|r| r.sender_name)
            .unwrap_or_default();
        let key = TransferKey::Receive(id);
        self.finish(key, "Reçu");
        if let (Some(first), Some(transfer)) =
            (paths.first(), self.state.borrow().transfers.get(&key))
        {
            let button = gtk::Button::builder()
                .icon_name("folder-open-symbolic")
                .tooltip_text("Afficher dans le dossier")
                .valign(gtk::Align::Center)
                .build();
            button.add_css_class("flat");
            let file = gio::File::for_path(first);
            let window = self.window.clone();
            button.connect_clicked(move |_| {
                gtk::FileLauncher::new(Some(&file)).open_containing_folder(
                    Some(&window),
                    None::<&gio::Cancellable>,
                    |_| {},
                );
            });
            transfer.row.add_suffix(&button);
        }
        if !self.window.is_active() {
            let notification = gio::Notification::new("Fichiers reçus");
            notification.set_body(Some(&format!(
                "{} de {sender}",
                plural(paths.len(), "fichier", "fichiers")
            )));
            self.app.send_notification(None, &notification);
        }
    }

    /// Links are offered, never opened unasked.
    fn received_urls(&self, id: u64, urls: Vec<String>) {
        let key = TransferKey::Receive(id);
        self.finish(key, "Lien reçu");
        let state = self.state.borrow();
        let Some(transfer) = state.transfers.get(&key) else {
            return;
        };
        for url in urls {
            let button = gtk::Button::builder()
                .icon_name("web-browser-symbolic")
                .tooltip_text(&url)
                .valign(gtk::Align::Center)
                .build();
            button.add_css_class("flat");
            let window = self.window.clone();
            button.connect_clicked(move |_| {
                gtk::UriLauncher::new(&url).launch(
                    Some(&window),
                    None::<&gio::Cancellable>,
                    |_| {},
                );
            });
            transfer.row.add_suffix(&button);
        }
    }

    fn send_done(&self, transfer: u64) {
        self.finish(TransferKey::Send(transfer), "Envoyé");
    }

    fn add_transfer(&self, key: TransferKey, title: &str, status: &str, icon: &str) {
        let row = adw::ActionRow::builder()
            .title(title)
            .subtitle(status)
            .use_markup(false)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(icon));
        let bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .width_request(96)
            .build();
        row.add_suffix(&bar);
        self.transfers_group.add(&row);
        self.transfers_group.set_visible(true);
        self.state
            .borrow_mut()
            .transfers
            .insert(key, TransferRow { row, bar });
    }

    fn set_status(&self, key: TransferKey, status: &str) {
        if let Some(t) = self.state.borrow().transfers.get(&key) {
            t.row.set_subtitle(status);
        }
    }

    fn progress(&self, key: TransferKey, done: u64, total: u64, verb: &str) {
        if let Some(t) = self.state.borrow().transfers.get(&key) {
            t.bar.set_fraction(if total == 0 {
                1.0
            } else {
                done as f64 / total as f64
            });
            t.row.set_subtitle(&format!(
                "{} sur {} {verb}",
                format_size(done),
                format_size(total)
            ));
        }
    }

    fn finish(&self, key: TransferKey, status: &str) {
        if let Some(t) = self.state.borrow().transfers.get(&key) {
            t.bar.set_visible(false);
            t.row.set_subtitle(status);
            t.row
                .add_suffix(&gtk::Image::from_icon_name("object-select-symbolic"));
        }
    }

    fn failed(&self, key: TransferKey, reason: &str) {
        if let Some(t) = self.state.borrow().transfers.get(&key) {
            t.bar.set_visible(false);
            t.row.set_subtitle(reason);
            t.row.add_css_class("error");
        }
        self.toast(reason);
    }
}

fn incoming_notification(id: u64) -> String {
    format!("incoming-{id}")
}

fn device_icon(model: Option<&str>) -> &'static str {
    match model {
        Some(m) if m.contains("iPhone") => "phone-symbolic",
        Some(m) if m.contains("iPad") => "tablet-symbolic",
        Some(m) if m.contains("Mac") => "computer-symbolic",
        _ => "network-wireless-symbolic",
    }
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n > 1 { many } else { one })
}
