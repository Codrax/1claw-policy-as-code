// no windows_subsystem attribute: it's a CLI first (CI), GUI second

mod access;
mod api;
mod cli;
mod lint;
mod model;
mod plan;
#[cfg(feature = "gui")]
mod app;
#[cfg(feature = "gui")]
mod config;
#[cfg(feature = "gui")]
mod theme;
#[cfg(feature = "gui")]
mod ui;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if let Some(code) = cli::run(&args) {
        std::process::exit(code);
    }
    #[cfg(feature = "gui")]
    {
        let opts = eframe::NativeOptions {
            viewport: eframe::egui::ViewportBuilder::default()
                .with_title("Claw Plan")
                .with_app_id("claw-plan")
                .with_inner_size([1280.0, 800.0])
                .with_min_inner_size([960.0, 560.0]),
            ..Default::default()
        };
        if let Err(e) = eframe::run_native("Claw Plan", opts, Box::new(|cc| Ok(Box::new(app::App::new(cc))))) {
            eprintln!("claw-plan: {e}");
            std::process::exit(1);
        }
    }
    #[cfg(not(feature = "gui"))]
    {
        eprintln!("built without the gui, see claw-plan --help");
        std::process::exit(2);
    }
}
