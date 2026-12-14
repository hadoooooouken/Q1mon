#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod poller;
mod protocol;
mod state;
mod ui;

use std::sync::{Arc, Mutex};

use eframe::egui;

use crate::poller::spawn_poller;
use crate::state::MonitorState;
use crate::ui::{FULL_HEIGHT, FULL_WIDTH, UpsMonitorApp};

fn parse_cli_args() -> (String, bool) {
    let mut port = "COM3".to_string();
    let mut mock = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mock" => mock = true,
            "--port" => {
                if let Some(p) = args.next() {
                    port = p;
                }
            }
            _ if arg.starts_with("--port=") => {
                if let Some(p) = arg.strip_prefix("--port=") {
                    port = p.to_string();
                }
            }
            _ => {}
        }
    }

    (port, mock)
}

fn main() -> eframe::Result {
    let (port, mock) = parse_cli_args();
    let initial_label = if mock { "MOCK".to_string() } else { port };
    let shared_state = Arc::new(Mutex::new(MonitorState::new(initial_label)));
    let app_icon = eframe::icon_data::from_png_bytes(&include_bytes!("../assets/icon.png")[..])
        .expect("valid embedded app icon");

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Q1mon")
            .with_icon(std::sync::Arc::new(app_icon))
            .with_inner_size([FULL_WIDTH, FULL_HEIGHT])
            .with_min_inner_size([340.0, 500.0])
            .with_resizable(true),
        ..Default::default()
    };

    eframe::run_native(
        "Q1mon",
        native_options,
        Box::new(move |cc| {
            cc.egui_ctx.set_theme(egui::Theme::Dark);
            cc.egui_ctx
                .send_viewport_cmd(egui::ViewportCommand::SetTheme(egui::SystemTheme::Dark));
            let cmd_tx = spawn_poller(Arc::clone(&shared_state), cc.egui_ctx.clone(), mock);
            Ok(Box::new(UpsMonitorApp::new(shared_state, cmd_tx)))
        }),
    )
}
