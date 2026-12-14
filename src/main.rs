#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod poller;
mod protocol;
mod settings;
mod state;
mod tray;
mod ui;

use std::sync::{Arc, Mutex, mpsc};

use eframe::egui;

use crate::poller::spawn_poller;
use crate::settings::AppSettings;
use crate::state::MonitorState;
use crate::tray::{TrayHandle, acquire_single_instance};
use crate::ui::{FULL_HEIGHT, FULL_WIDTH, UpsMonitorApp};

fn parse_cli_args() -> (Option<String>, bool) {
    let mut port = None;
    let mut mock = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--mock" => mock = true,
            "--port" => {
                if let Some(p) = args.next() {
                    port = Some(p);
                }
            }
            _ if arg.starts_with("--port=") => {
                if let Some(p) = arg.strip_prefix("--port=") {
                    port = Some(p.to_string());
                }
            }
            _ => {}
        }
    }

    (port, mock)
}

fn main() -> eframe::Result {
    let (cli_port, mock) = parse_cli_args();
    let _single_instance = if !mock {
        match acquire_single_instance() {
            Some(guard) => Some(guard),
            None => return Ok(()),
        }
    } else {
        None
    };

    let settings = AppSettings::load();
    let initial_label = if mock {
        "MOCK".to_string()
    } else {
        cli_port.unwrap_or_else(|| settings.port.clone())
    };

    let shared_state = Arc::new(Mutex::new({
        let mut st = MonitorState::new(initial_label);
        st.auto_shutdown_enabled = settings.auto_shutdown_enabled;
        st
    }));

    let app_icon = eframe::icon_data::from_png_bytes(&include_bytes!("../assets/icon.png")[..])
        .expect("valid embedded app icon");

    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Q1mon")
            .with_icon(Arc::new(app_icon))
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

            let (cmd_tx, cmd_rx) = mpsc::channel();
            let tray = TrayHandle::spawn(
                cc.egui_ctx.clone(),
                cmd_tx.clone(),
                settings.auto_shutdown_enabled,
                mock,
            );
            spawn_poller(
                Arc::clone(&shared_state),
                cmd_rx,
                cc.egui_ctx.clone(),
                tray.clone(),
                mock,
            );

            Ok(Box::new(UpsMonitorApp::new(shared_state, cmd_tx, tray)))
        }),
    )
}
