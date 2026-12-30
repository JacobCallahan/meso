/*
 * Meso: Rust/GTK4 Linux desktop weather application.
 *
 * Entry point: initializes tracing, creates the GTK4 application,
 * builds the main window, and runs the event loop.
 */

// GTK4 TreeView/TreeStore family was deprecated in 4.10; migration to
// GtkListView is a significant refactor deferred to future work.
#![allow(deprecated)]

mod alerts_pane;
mod app;
mod config;
mod export_dialog;
mod forecast_pane;
mod gl_blit;
mod location_panel;
mod models_pane;
mod national_pane;
mod observations_pane;
mod panel;
mod radar_overlay_dialog;
mod radar_pane;
mod refs_products;
mod refs_render;
mod runtime;
mod satellite_pane;
mod settings_panel;
mod soundings_pane;
mod spc_pane;
mod text_pane;
mod ui;
mod updraft_settings;

use app::WxApplication;

fn main() {
    // Initialize structured logging
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::from_default_env()
                .add_directive("meso=info".parse().unwrap()),
        )
        .init();

    tracing::info!("meso starting");

    // GApplication rejects unknown flags, so consume --dev before it parses args.
    let mut args: Vec<String> = std::env::args().collect();
    let dev = args.iter().skip(1).any(|a| a == "--dev");
    args.retain(|a| a != "--dev");
    export_dialog::set_dev_mode(dev);

    let app = WxApplication::new();
    let exit_code = app.run_with_args(&args);
    std::process::exit(exit_code);
}
