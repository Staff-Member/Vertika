#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod backup;
mod cache;
mod chrome;
mod codecs;
mod db;
mod decode;
mod display;
mod downloads;
mod fonts;
mod gpu;
mod health;
mod keys;
mod layout;
mod net;
mod open_log;
mod library;
mod scan;
mod scroll;
mod single;
mod source;
mod sources;
mod theme;
mod tray;
mod updates;

use std::path::PathBuf;

use eframe::egui;

fn main() -> eframe::Result {
    let started = std::time::Instant::now();
    if std::env::args().nth(1).as_deref() == Some("--check-sources") {
        // The release build has no console, so the report goes to a file.
        let report = sources::check_all();
        let out = std::env::args().nth(2).unwrap_or_else(|| "source-check.txt".into());
        let _ = std::fs::write(&out, &report);
        print!("{report}");
        return Ok(());
    }
    if std::env::args().nth(1).as_deref() == Some("--check-import") {
        // Checks a Suwayomi backup against the live sites (nothing is saved).
        let backup = std::env::args().nth(2).unwrap_or_default();
        let report = backup::check(std::path::Path::new(&backup));
        let out = std::env::args().nth(3).unwrap_or_else(|| "import-check.txt".into());
        let _ = std::fs::write(&out, &report);
        print!("{report}");
        return Ok(());
    }
    let initial = std::env::args_os().nth(1).map(PathBuf::from).map(|p| std::path::absolute(&p).unwrap_or(p));
    let Some(instance) = single::claim(initial.as_deref()) else {
        // Vertika is already running and was asked to come forward.
        return Ok(());
    };
    // An update downloaded earlier and not installed at quit: installed
    // now, and the installer starts the new version. (Not when opening a
    // file: that would be lost.)
    if initial.is_none() && updates::install_staged_at_start() {
        drop(instance);
        return Ok(());
    }
    forget_cached_name();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Vertika")
            .with_app_id("vertika")
            .with_inner_size([960.0, 1040.0])
            .with_min_inner_size([320.0, 240.0])
            .with_drag_and_drop(true)
            // Vertika draws its own title bar (see `chrome`).
            .with_decorations(false)
            .with_icon(icon()),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: gpu::options(),
        // Portable mode keeps the window and settings file with the rest.
        persistence_path: library::portable_dir().map(|d| d.join("app.ron")),
        ..Default::default()
    };
    eframe::run_native(
        "Vertika",
        options,
        Box::new(move |cc| Ok(Box::new(app::ReaderApp::new(cc, initial, started, instance)))),
    )
}

/// Windows remembers an exe's description (the name Task Manager groups it
/// under) per path, and keeps showing an old build's even after the exe
/// changes. Dropping this exe's remembered entry makes Windows read the
/// current one ("Vertika") again. Runs in the background; harmless if absent.
fn forget_cached_name() {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let Ok(exe) = std::env::current_exe() else { return };
        let _ = std::thread::Builder::new().name("muicache".into()).spawn(move || {
            const NO_WINDOW: u32 = 0x0800_0000;
            let key = r"HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\Shell\MuiCache";
            for value in ["FriendlyAppName", "ApplicationCompany"] {
                let _ = std::process::Command::new("reg")
                    .args(["delete", key, "/v", &format!("{}.{value}", exe.display()), "/f"])
                    .creation_flags(NO_WINDOW)
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status();
            }
        });
    }
}

/// The window and taskbar icon.
fn icon() -> egui::IconData {
    let img = image::load_from_memory(include_bytes!("../assets/vertika-256.png"))
        .map(|i| i.into_rgba8())
        .unwrap_or_default();
    egui::IconData { width: img.width(), height: img.height(), rgba: img.into_raw() }
}
