#![windows_subsystem = "windows"]
use rustmoments::{config, daemon, install, ipc, trf, ui, util};

fn main() {
    unsafe {
        use windows::Win32::UI::HiDpi::*;
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let arg = std::env::args().nth(1).unwrap_or_default();
    let r = match arg.as_str() {
        "--daemon" => daemon::run(),
        "--uninstall" => install::uninstall(),
        // Servisin tepsi menüsünden açılır
        "--ui" => ui::run(),
        // Oyun kapanınca servis açar
        "--ozet" => ui::run_summary(),
        _ => {
            // Normal açılış: kayıt servisi yoksa başlat, sonra arayüzü göster
            if ipc::daemon_window().is_none() {
                if let Err(e) = util::spawn_self(&["--daemon"]) {
                    config::Config::load();
                    daemon::toast::message_box(&trf!("Kayıt servisi başlatılamadı: {e}", "Could not start the recording service: {e}"));
                }
            }
            ui::run()
        }
    };
    if let Err(e) = r {
        util::log(&format!("ölümcül: {e}"));
        daemon::toast::message_box(&e);
    }
}
