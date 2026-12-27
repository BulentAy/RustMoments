//! Kurulum programı: RustMoments.exe'yi içinde taşır. `paketle.ps1` ile derlenir.
#![windows_subsystem = "windows"]

static PAYLOAD: &[u8] = include_bytes!(env!("RUSTMOMENT_EXE"));

fn main() {
    if let Err(e) = rustmoments::install::setup(PAYLOAD) {
        if std::env::args().any(|a| a == "--sessiz") {
            std::process::exit(1);
        }
        rustmoments::daemon::toast::message_box(&e);
    }
}
