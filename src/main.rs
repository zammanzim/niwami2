//! Niwami2 entry point: parses CLI flags, prepares local folders and opens the window.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::path::PathBuf;

use clap::Parser;
use niwami2::app::App;
use niwami2::backend::{Backend, Waker};
use niwami2::paths::AppPaths;

/// A lightweight WhatsApp desktop client for Windows (Phase 1 MVP).
#[derive(Debug, Parser)]
#[command(name = "niwami2", version, about)]
struct Cli {
    /// Folder for this app's account data (overrides NIWAMI2_DATA_DIR).
    #[arg(long, value_name = "DIR")]
    data_dir: Option<PathBuf>,
    /// Log more from the WhatsApp library.
    #[arg(short, long)]
    verbose: bool,
}

fn default_log_filter(verbose: bool) -> &'static str {
    if verbose {
        "info,niwami2=debug,whatsapp_rust=debug,wacore=debug"
    } else {
        // Protocol internals stay quiet at the default level; our own layer
        // logs aggregate counts and generic errors only.
        "warn,niwami2=info,Client=info"
    }
}

fn main() -> eframe::Result<()> {
    let cli = Cli::parse();
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or(default_log_filter(cli.verbose)),
    )
    .format_timestamp_secs()
    .init();

    let paths = match &cli.data_dir {
        Some(dir) => AppPaths::with_root(dir),
        None => match AppPaths::discover() {
            Ok(paths) => paths,
            Err(error) => {
                log::error!("folder data tidak dapat ditentukan: {error}");
                return Err(eframe::Error::AppCreation(error.into()));
            }
        },
    };
    if let Err(error) = paths.ensure() {
        log::error!("folder data tidak dapat disiapkan: {error}");
        return Err(eframe::Error::AppCreation(error.into()));
    }

    let waker = Waker::new();
    let backend = match Backend::spawn(paths, waker.clone()) {
        Ok(backend) => backend,
        Err(error) => {
            log::error!("backend tidak dapat dimulai: {error}");
            return Err(eframe::Error::AppCreation(error.into()));
        }
    };

    let viewport = egui::ViewportBuilder::default()
        .with_title("Niwami2")
        .with_app_id("niwami2")
        .with_inner_size([1120.0, 760.0])
        .with_min_inner_size([620.0, 520.0]);
    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "Niwami2",
        options,
        Box::new(move |cc| Ok(Box::new(App::new(cc, &waker, backend)))),
    )
}
