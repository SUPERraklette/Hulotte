//! Hulotte: AirDrop for GNOME, on top of owly.
//!
//! `hulotte --debug` (or HULOTTE_DEBUG=1) logs everything to the terminal
//! and to ~/.cache/hulotte/debug.log.

mod diagnostic_ui;
mod settings;
mod ui;

use std::cell::OnceCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

pub const APP_ID: &str = "io.github.clacharm.Hulotte";

/// The tracing filter of the debug mode, unless HULOTTE_DEBUG gives one.
const DEBUG_FILTER: &str =
    "info,hulotte=debug,hulotte_core=debug,owly_airdrop=debug,owlyd=debug,localsend=debug";

fn main() -> glib::ExitCode {
    // --debug is ours: GApplication would take it for a file to open.
    let mut args: Vec<String> = std::env::args().collect();
    let flag = args.iter().any(|a| a == "--debug");
    args.retain(|a| a != "--debug");
    let env = std::env::var("HULOTTE_DEBUG")
        .ok()
        .filter(|v| !v.is_empty() && v != "0");
    if flag || env.is_some() {
        let filter = env
            .filter(|v| v != "1")
            .unwrap_or_else(|| DEBUG_FILTER.to_string());
        hulotte_core::debug::init(&filter);
    }

    let app = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_OPEN)
        .build();

    // One window per application: a second launch, or "Open with Hulotte"
    // from Nautilus, reaches the running instance through GApplication.
    let ui: Rc<OnceCell<Rc<ui::Ui>>> = Rc::default();
    let get = {
        let ui = ui.clone();
        move |app: &adw::Application| ui.get_or_init(|| ui::Ui::new(app)).clone()
    };

    // GTK is only initialised once the application starts up.
    app.connect_startup(|_| gtk::Window::set_default_icon_name(APP_ID));

    let activate = get.clone();
    app.connect_activate(move |app| activate(app).present());
    app.connect_open(move |app, files, _hint| {
        let ui = get(app);
        ui.offer_files(files.iter().filter_map(|f| f.path()).collect());
        ui.present();
    });
    app.run_with_args(&args)
}
