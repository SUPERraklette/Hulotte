//! The Diagnostic window: hulotte-core's checks, with their fixes.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use hulotte_core::diagnostic::{self, Check, Fix, Input, Section, Status};

struct View {
    dialog: adw::PreferencesDialog,
    page: adw::PreferencesPage,
    groups: RefCell<Vec<adw::PreferencesGroup>>,
    report: RefCell<String>,
    /// Builds the input afresh for each run: the state may have changed.
    input: Box<dyn Fn() -> Input>,
}

/// Opens the Diagnostic window over `parent` and runs the checks.
pub fn present(parent: &impl IsA<gtk::Widget>, input: impl Fn() -> Input + 'static) {
    let dialog = adw::PreferencesDialog::new();
    dialog.set_title("Diagnostic");
    dialog.set_search_enabled(false);
    // Room for every section; it still shrinks on small screens.
    dialog.set_content_width(680);
    dialog.set_content_height(820);
    let page = adw::PreferencesPage::new();
    dialog.add(&page);
    let view = Rc::new(View {
        dialog: dialog.clone(),
        page,
        groups: RefCell::default(),
        report: RefCell::default(),
        input: Box::new(input),
    });
    run(&view);
    dialog.present(Some(parent));
}

fn run(view: &Rc<View>) {
    clear(view);
    let waiting = adw::PreferencesGroup::new();
    let row = adw::ActionRow::builder()
        .title("Vérification en cours…")
        .build();
    row.add_prefix(&gtk::Spinner::builder().spinning(true).build());
    waiting.add(&row);
    add_group(view, waiting);

    let input = (view.input)();
    let view = view.clone();
    glib::spawn_future_local(async move {
        let checks = gio::spawn_blocking(move || diagnostic::run(&input))
            .await
            .unwrap_or_default();
        show(&view, &checks);
    });
}

fn clear(view: &View) {
    for group in view.groups.borrow_mut().drain(..) {
        view.page.remove(&group);
    }
}

fn add_group(view: &View, group: adw::PreferencesGroup) {
    view.page.add(&group);
    view.groups.borrow_mut().push(group);
}

fn show(view: &Rc<View>, checks: &[Check]) {
    clear(view);
    *view.report.borrow_mut() = diagnostic::report(checks);

    let errors = checks.iter().filter(|c| c.status == Status::Error).count();
    let warnings = checks
        .iter()
        .filter(|c| c.status == Status::Warning)
        .count();
    let summary = adw::PreferencesGroup::new();
    let (title, icon, class) = match (errors, warnings) {
        (0, 0) => (
            "Tout est en ordre".to_string(),
            "emblem-ok-symbolic",
            "success",
        ),
        (0, w) => (
            format!("{w} point{} à vérifier", if w > 1 { "s" } else { "" }),
            "dialog-warning-symbolic",
            "warning",
        ),
        (e, _) => (
            format!("{e} problème{}", if e > 1 { "s" } else { "" }),
            "dialog-error-symbolic",
            "error",
        ),
    };
    // Name what is wrong: the rows may be far below.
    let problems: Vec<String> = checks
        .iter()
        .filter(|c| matches!(c.status, Status::Error | Status::Warning))
        .map(|c| format!("{} : {}", c.section.title(), c.title))
        .collect();
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(if problems.is_empty() {
            "Rien ne bloque les échanges.".to_string()
        } else {
            format!("{} — détails ci-dessous", problems.join(" · "))
        })
        .use_markup(false)
        .build();
    let image = gtk::Image::from_icon_name(icon);
    image.add_css_class(class);
    row.add_prefix(&image);

    let rerun = gtk::Button::builder()
        .icon_name("view-refresh-symbolic")
        .tooltip_text("Relancer le diagnostic")
        .valign(gtk::Align::Center)
        .build();
    rerun.add_css_class("flat");
    let weak = Rc::downgrade(view);
    rerun.connect_clicked(move |_| {
        if let Some(view) = weak.upgrade() {
            run(&view);
        }
    });
    let copy = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .tooltip_text("Copier le rapport")
        .valign(gtk::Align::Center)
        .build();
    copy.add_css_class("flat");
    let weak = Rc::downgrade(view);
    copy.connect_clicked(move |button| {
        if let Some(view) = weak.upgrade() {
            button.clipboard().set_text(&view.report.borrow());
            view.dialog.add_toast(adw::Toast::new("Rapport copié"));
        }
    });
    row.add_suffix(&rerun);
    row.add_suffix(&copy);
    summary.add(&row);
    add_group(view, summary);

    // Sections with something to fix come first.
    let troubled = |section: Section| {
        checks
            .iter()
            .any(|c| c.section == section && matches!(c.status, Status::Error | Status::Warning))
    };
    let mut ordered: Vec<&Check> = checks.iter().collect();
    ordered.sort_by_key(|c| (!troubled(c.section), c.section));

    let mut current: Option<(Section, adw::PreferencesGroup)> = None;
    for check in ordered {
        if current.as_ref().map(|(s, _)| *s) != Some(check.section) {
            if let Some((_, group)) = current.take() {
                add_group(view, group);
            }
            current = Some((
                check.section,
                adw::PreferencesGroup::builder()
                    .title(check.section.title())
                    .build(),
            ));
        }
        let (_, group) = current.as_ref().expect("set above");
        group.add(&check_row(view, check));
    }
    if let Some((_, group)) = current {
        add_group(view, group);
    }
}

fn check_row(view: &Rc<View>, check: &Check) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(&check.title)
        .subtitle(&check.detail)
        .use_markup(false)
        .subtitle_selectable(true)
        .build();
    let (icon, class) = match check.status {
        Status::Ok => ("emblem-ok-symbolic", "success"),
        Status::Info => ("dialog-information-symbolic", "dim-label"),
        Status::Warning => ("dialog-warning-symbolic", "warning"),
        Status::Error => ("dialog-error-symbolic", "error"),
    };
    let image = gtk::Image::from_icon_name(icon);
    image.add_css_class(class);
    row.add_prefix(&image);

    match &check.fix {
        Some(Fix::Run { label, argv }) => {
            let button = fix_button(label);
            button.add_css_class("suggested-action");
            let argv = argv.clone();
            let weak = Rc::downgrade(view);
            button.connect_clicked(move |button| {
                let Some(view) = weak.upgrade() else { return };
                button.set_sensitive(false);
                let argv: Vec<&std::ffi::OsStr> = argv.iter().map(std::ffi::OsStr::new).collect();
                let process = gio::Subprocess::newv(&argv, gio::SubprocessFlags::STDERR_PIPE);
                glib::spawn_future_local(async move {
                    let result = match process {
                        Ok(process) => process.wait_check_future().await,
                        Err(err) => Err(err),
                    };
                    let message = match result {
                        Ok(()) => "Corrigé".to_string(),
                        Err(err) => format!("Échec : {}", err.message()),
                    };
                    let toast = adw::Toast::new(&message);
                    toast.set_use_markup(false);
                    view.dialog.add_toast(toast);
                    run(&view);
                });
            });
            row.add_suffix(&button);
        }
        Some(Fix::Copy { label, text }) => {
            let button = fix_button(label);
            let text = text.clone();
            let weak = Rc::downgrade(view);
            button.connect_clicked(move |button| {
                button.clipboard().set_text(&text);
                if let Some(view) = weak.upgrade() {
                    view.dialog.add_toast(adw::Toast::new(
                        "Commande copiée : collez-la dans un terminal",
                    ));
                }
            });
            row.add_suffix(&button);
        }
        None => {}
    }
    row
}

fn fix_button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .build()
}
