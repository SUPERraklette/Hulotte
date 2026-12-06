//! Prints Hulotte's diagnostic, as the Diagnostic window shows it.
//!
//!   cargo run -p hulotte-core --example diagnostic
fn main() {
    let home = std::env::var("HOME").unwrap_or_default();
    let input = hulotte_core::diagnostic::Input {
        localsend_enabled: true,
        localsend_port: 53317,
        localsend_listening: false,
        download_dir: format!("{home}/Téléchargements").into(),
        identity_dir: format!("{home}/.config/hulotte/localsend").into(),
        airdrop_enabled: true,
        airdrop_simulation: false,
    };
    print!(
        "{}",
        hulotte_core::diagnostic::report(&hulotte_core::diagnostic::run(&input))
    );
}
