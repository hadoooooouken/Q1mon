use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use chrono::Local;
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Layout, Margin, Painter, Pos2,
    Rect, RichText, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2, ViewportCommand, WindowLevel,
};

use crate::poller::PollerCommand;
use crate::protocol::UpsState;
use crate::state::{AUTO_SHUTDOWN_THRESHOLD_PCT, MonitorState, VoltageSample};
use crate::tray::TrayHandle;

// OLED Dark Palette (from ui_concept/tokens.json)
const BG_BLACK: Color32 = Color32::from_rgb(0x00, 0x00, 0x00);
const SURFACE_SUBTLE: Color32 = Color32::from_rgb(0x0B, 0x0B, 0x0D);
const SURFACE_HOVER: Color32 = Color32::from_rgb(0x14, 0x14, 0x18);
const TRACK_DARK: Color32 = Color32::from_rgb(0x18, 0x18, 0x1B);
const HAIRLINE: Color32 = Color32::from_rgb(0x1F, 0x1F, 0x23);
const BORDER_ACTIVE: Color32 = Color32::from_rgb(0x3F, 0x3F, 0x46);
const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xF4, 0xF4, 0xF5);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(0xA1, 0xA1, 0xAA);
const TEXT_MUTED: Color32 = Color32::from_rgb(0x71, 0x71, 0x7A);

// State Accent Colors
const ACCENT_ONLINE: Color32 = Color32::from_rgb(0xE4, 0xE4, 0xE7);
const ACCENT_CHARGING: Color32 = Color32::from_rgb(0x10, 0xB9, 0x81);
const ACCENT_ON_BATTERY: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);
const ACCENT_AVR: Color32 = Color32::from_rgb(0x38, 0xBD, 0xF8);
const ACCENT_CRITICAL: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);
const ACCENT_DISCONNECTED: Color32 = Color32::from_rgb(0x52, 0x52, 0x5B);

pub const FULL_WIDTH: f32 = 380.0;
pub const FULL_HEIGHT: f32 = 560.0;
pub const FULL_DRAWER_HEIGHT: f32 = 810.0;
pub const MINI_WIDTH: f32 = 248.0;
pub const MINI_HEIGHT: f32 = 56.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeroStyle {
    Ring,
    Monolith,
}

#[derive(Clone)]
struct UiSnapshot {
    port_name: String,
    available_ports: Vec<String>,
    connected: bool,
    ups_state: UpsState,
    battery_percent: u8,
    battery_voltage: Option<f32>,
    input_voltage: Option<f32>,
    output_voltage: Option<f32>,
    load_percent: Option<u8>,
    frequency_hz: Option<f32>,
    temperature_c: Option<f32>,
    utility_fail: bool,
    last_error: Option<String>,
    auto_shutdown_enabled: bool,
    shutdown_remaining_secs: Option<i64>,
    voltage_history: Vec<VoltageSample>,
    events: Vec<crate::state::EventEntry>,
}

pub struct UpsMonitorApp {
    state: Arc<Mutex<MonitorState>>,
    cmd_tx: mpsc::Sender<PollerCommand>,
    tray: TrayHandle,
    hero_style: HeroStyle,
    mini_mode: bool,
    drawer_open: bool,
    port_menu_open: bool,
    style_configured: bool,
    was_minimized: bool,
}

impl Drop for UpsMonitorApp {
    fn drop(&mut self) {
        self.tray.shutdown_tray();
    }
}

impl UpsMonitorApp {
    pub fn new(
        state: Arc<Mutex<MonitorState>>,
        cmd_tx: mpsc::Sender<PollerCommand>,
        tray: TrayHandle,
    ) -> Self {
        Self {
            state,
            cmd_tx,
            tray,
            hero_style: HeroStyle::Ring,
            mini_mode: false,
            drawer_open: false,
            port_menu_open: false,
            style_configured: false,
            was_minimized: false,
        }
    }

    fn snapshot(&self) -> UiSnapshot {
        let guard = self.state.lock().expect("state lock poisoned");
        let latest = guard.latest;
        let now = Local::now();
        let include_drawer = self.drawer_open && !self.mini_mode;
        UiSnapshot {
            port_name: guard.port_name.clone(),
            available_ports: guard.available_ports.clone(),
            connected: guard.connected,
            ups_state: guard.ups_state,
            battery_percent: guard.battery_percent,
            battery_voltage: guard.battery_pack_voltage,
            input_voltage: latest.map(|r| r.input_voltage),
            output_voltage: latest.map(|r| r.output_voltage),
            load_percent: latest.map(|r| r.load_percent),
            frequency_hz: latest.map(|r| r.frequency_hz),
            temperature_c: latest.and_then(|r| r.temperature_c),
            utility_fail: latest.is_some_and(|r| r.status.utility_fail),
            last_error: guard.last_error.clone(),
            auto_shutdown_enabled: guard.auto_shutdown_enabled,
            shutdown_remaining_secs: guard.shutdown_remaining_secs(now),
            voltage_history: if include_drawer {
                guard.voltage_history.iter().cloned().collect()
            } else {
                Vec::new()
            },
            events: if include_drawer {
                guard.events.iter().cloned().collect()
            } else {
                Vec::new()
            },
        }
    }

    fn configure_oled_style(&mut self, ctx: &egui::Context) {
        if self.style_configured {
            return;
        }
        self.style_configured = true;

        ctx.set_theme(egui::Theme::Dark);
        ctx.send_viewport_cmd(ViewportCommand::SetTheme(egui::SystemTheme::Dark));

        // Append built-in Hack font as fallback for Proportional so arrows (→) render cleanly without system_fonts.
        let mut fonts = egui::FontDefinitions::default();
        if let Some(prop) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            prop.push("Hack".to_owned());
        }
        ctx.set_fonts(fonts);

        let mut visuals = egui::Visuals::dark();
        visuals.panel_fill = BG_BLACK;
        visuals.window_fill = SURFACE_SUBTLE;
        visuals.extreme_bg_color = BG_BLACK;
        visuals.faint_bg_color = SURFACE_SUBTLE;
        visuals.window_stroke = Stroke::new(1.0, HAIRLINE);
        visuals.widgets.noninteractive.bg_fill = BG_BLACK;
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
        visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.inactive.bg_fill = SURFACE_SUBTLE;
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, HAIRLINE);
        visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT_MUTED);
        visuals.widgets.hovered.bg_fill = SURFACE_HOVER;
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, BORDER_ACTIVE);
        visuals.widgets.hovered.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.widgets.active.bg_fill = SURFACE_HOVER;
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, BORDER_ACTIVE);
        visuals.widgets.active.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(0xE4, 0xE4, 0xE7, 28);
        visuals.selection.stroke = Stroke::new(1.0, TEXT_PRIMARY);
        visuals.window_shadow = egui::epaint::Shadow::NONE;
        visuals.popup_shadow = egui::epaint::Shadow::NONE;

        ctx.set_visuals(visuals);
    }

    fn toggle_mini_mode(&mut self, ctx: &egui::Context) {
        self.mini_mode = !self.mini_mode;
        self.port_menu_open = false;
        if self.mini_mode {
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::AlwaysOnTop));
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(
                MINI_WIDTH,
                MINI_HEIGHT,
            )));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(
                MINI_WIDTH,
                MINI_HEIGHT,
            )));
        } else {
            let h = if self.drawer_open {
                FULL_DRAWER_HEIGHT
            } else {
                FULL_HEIGHT
            };
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(WindowLevel::Normal));
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(Vec2::new(340.0, 500.0)));
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(FULL_WIDTH, h)));
        }
    }

    fn toggle_drawer(&mut self, ctx: &egui::Context) {
        self.drawer_open = !self.drawer_open;
        let target_h = if self.drawer_open {
            FULL_DRAWER_HEIGHT
        } else {
            FULL_HEIGHT
        };
        ctx.send_viewport_cmd(ViewportCommand::InnerSize(Vec2::new(FULL_WIDTH, target_h)));
    }
}

impl eframe::App for UpsMonitorApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.configure_oled_style(&ctx);

        // Closing via window 'X' or minimizing via '_' hides cleanly into the System Tray.
        // Only "Exit" from the tray context menu actually terminates the monitor.
        if ctx.input(|i| i.viewport().close_requested()) && !self.tray.should_exit() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.tray.set_window_visible(false);
        }

        let is_minimized = ctx.input(|i| i.viewport().minimized) == Some(true);
        if is_minimized && !self.was_minimized {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.tray.set_window_visible(false);
        }
        self.was_minimized = is_minimized;

        let snap = self.snapshot();
        let window_visible = self.tray.is_window_visible();

        if window_visible && snap.shutdown_remaining_secs.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }

        // Only animate continuously during states with breathing/pulsing glow when visible to keep hidden CPU/GPU near 0%.
        let pulse = match snap.ups_state {
            UpsState::Charging => {
                if window_visible {
                    ctx.request_repaint_after(Duration::from_millis(33));
                }
                let t = ctx.input(|i| i.time) as f32;
                0.5 + 0.5 * (t * 2.1).sin()
            }
            UpsState::Critical => {
                if window_visible {
                    ctx.request_repaint_after(Duration::from_millis(33));
                }
                let t = ctx.input(|i| i.time) as f32;
                0.5 + 0.5 * (t * 4.0).sin()
            }
            _ => 0.0,
        };

        let accent = state_accent(snap.ups_state);

        if self.mini_mode {
            self.render_mini_mode(ui, &ctx, &snap, accent, pulse);
            return;
        }

        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_BLACK).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                self.render_top_bar(ui, &ctx, &snap);

                let available_h = ui.available_height();
                let banner_h = if snap.shutdown_remaining_secs.is_some() {
                    34.0
                } else {
                    0.0
                };
                let drawer_reserve = if self.drawer_open { 292.0 } else { 42.0 };
                let grid_h = 148.0;
                let hero_h = (available_h - grid_h - drawer_reserve - banner_h - 2.0).max(180.0);

                // Hero area (~60% of main view)
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), hero_h),
                    Layout::top_down(Align::Center),
                    |ui| {
                        self.render_hero(ui, &snap, accent, pulse);
                    },
                );

                if let Some(secs) = snap.shutdown_remaining_secs {
                    self.render_shutdown_banner(ui, secs);
                }

                paint_hairline_h(ui);

                // Bottom 2x2 metric grid
                ui.allocate_ui_with_layout(
                    Vec2::new(ui.available_width(), grid_h),
                    Layout::top_down(Align::Min),
                    |ui| {
                        render_metric_grid(ui, &snap);
                    },
                );

                paint_hairline_h(ui);

                // Expandable bottom drawer
                self.render_drawer(ui, &ctx, &snap);
            });
    }
}

impl UpsMonitorApp {
    fn render_top_bar(&mut self, ui: &mut Ui, ctx: &egui::Context, snap: &UiSnapshot) {
        let bar_rect = ui.allocate_space(Vec2::new(ui.available_width(), 46.0)).1;
        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(bar_rect.shrink2(Vec2::new(16.0, 8.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );

        let conn_dot_color = if snap.connected {
            ACCENT_CHARGING
        } else {
            ACCENT_DISCONNECTED
        };
        let (dot_rect, _) = bar_ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
        bar_ui.painter().circle_filled(dot_rect.center(), 3.0, conn_dot_color);

        let mut job = egui::text::LayoutJob::default();
        job.append(
            "UPS",
            0.0,
            egui::TextFormat {
                font_id: FontId::monospace(12.0),
                color: TEXT_SECONDARY,
                ..Default::default()
            },
        );
        job.append(
            &format!(" · {}", snap.port_name),
            0.0,
            egui::TextFormat {
                font_id: FontId::monospace(12.0),
                color: TEXT_SECONDARY,
                ..Default::default()
            },
        );

        let port_btn = bar_ui.add(
            egui::Button::new(job)
                .fill(if self.port_menu_open {
                    SURFACE_SUBTLE
                } else {
                    Color32::TRANSPARENT
                })
                .stroke(Stroke::new(
                    1.0,
                    if self.port_menu_open {
                        HAIRLINE
                    } else {
                        Color32::TRANSPARENT
                    },
                ))
                .corner_radius(CornerRadius::same(6)),
        );
        if port_btn.clicked() {
            self.port_menu_open = !self.port_menu_open;
            if self.port_menu_open {
                let _ = self.cmd_tx.send(PollerCommand::RefreshPorts);
            }
        }

        if self.port_menu_open {
            let popup_pos = Pos2::new(port_btn.rect.left(), port_btn.rect.bottom() + 4.0);
            let mut close_menu = false;
            let area_resp = egui::Area::new(egui::Id::unique("port_selector_popup"))
                .order(egui::Order::Foreground)
                .fixed_pos(popup_pos)
                .show(ctx, |ui| {
                    Frame::NONE
                        .fill(SURFACE_SUBTLE)
                        .stroke(Stroke::new(1.0, HAIRLINE))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::same(6))
                        .show(ui, |ui| {
                            ui.set_min_width(132.0);
                            if snap.available_ports.is_empty() {
                                ui.label(
                                    RichText::new("No COM ports")
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                            } else {
                                for port in &snap.available_ports {
                                    let selected = port == &snap.port_name;
                                    let text = if selected {
                                        RichText::new(format!("● {port}"))
                                            .size(12.0)
                                            .color(TEXT_PRIMARY)
                                            .monospace()
                                    } else {
                                        RichText::new(format!("  {port}"))
                                            .size(12.0)
                                            .color(TEXT_MUTED)
                                            .monospace()
                                    };
                                    if ui.selectable_label(selected, text).clicked() {
                                        let _ = self
                                            .cmd_tx
                                            .send(PollerCommand::SetPort(port.clone()));
                                        close_menu = true;
                                    }
                                }
                            }
                        });
                });
            if close_menu
                || (ctx.input(|i| i.pointer.any_click())
                    && !port_btn.hovered()
                    && !area_resp.response.hovered()
                    && !area_resp.response.contains_pointer())
            {
                self.port_menu_open = false;
            }
        }

        bar_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let mini_btn = ui.add(
                egui::Button::new(RichText::new("Mini").size(11.0).color(TEXT_SECONDARY))
                    .fill(SURFACE_SUBTLE)
                    .stroke(Stroke::new(1.0, HAIRLINE))
                    .corner_radius(CornerRadius::same(255)),
            );
            if mini_btn.clicked() {
                self.toggle_mini_mode(ctx);
            }

            ui.add_space(6.0);

            Frame::NONE
                .fill(SURFACE_SUBTLE)
                .stroke(Stroke::new(1.0, HAIRLINE))
                .corner_radius(CornerRadius::same(255))
                .inner_margin(Margin::symmetric(3, 2))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 2.0;
                        if segmented_pill_btn(
                            ui,
                            "Monolith",
                            self.hero_style == HeroStyle::Monolith,
                        )
                        .clicked()
                        {
                            self.hero_style = HeroStyle::Monolith;
                        }
                        if segmented_pill_btn(ui, "Arc", self.hero_style == HeroStyle::Ring)
                            .clicked()
                        {
                            self.hero_style = HeroStyle::Ring;
                        }
                    });
                });
        });
    }

    fn render_hero(&self, ui: &mut Ui, snap: &UiSnapshot, accent: Color32, pulse: f32) {
        let total_rect = ui.available_rect_before_wrap();
        ui.allocate_space(total_rect.size());
        let painter = ui.painter_at(total_rect);

        let badge_space = 48.0;
        let indicator_center = Pos2::new(
            total_rect.center().x,
            total_rect.top() + (total_rect.height() - badge_space) * 0.50,
        );

        // Subtle radial ambient glow matching ups_monitor_concept.html
        paint_ambient_glow(&painter, indicator_center, snap.ups_state, accent, pulse);

        let pct_num = if snap.connected {
            snap.battery_percent.to_string()
        } else {
            "--".to_string()
        };
        let volt_text = match snap.battery_voltage {
            Some(v) if snap.connected => format!("{v:.1} V"),
            _ => "--.- V".to_string(),
        };

        let fill_ratio = if snap.connected {
            (snap.battery_percent as f32 / 100.0).clamp(0.0, 1.0)
        } else {
            0.0
        };

        match self.hero_style {
            HeroStyle::Ring => {
                let radius = ((total_rect.height() - badge_space) * 0.37).clamp(74.0, 92.0);
                paint_ring_gauge(
                    &painter,
                    indicator_center,
                    radius,
                    fill_ratio,
                    accent,
                    snap.ups_state,
                    pulse,
                );

                paint_hero_percent(
                    &painter,
                    Pos2::new(indicator_center.x, indicator_center.y - 6.0),
                    &pct_num,
                    50.0,
                    22.0,
                );
                painter.text(
                    Pos2::new(indicator_center.x, indicator_center.y + 30.0),
                    Align2::CENTER_CENTER,
                    volt_text,
                    FontId::monospace(14.0),
                    TEXT_SECONDARY,
                );
            }
            HeroStyle::Monolith => {
                let cap_h = ((total_rect.height() - badge_space) * 0.74).clamp(155.0, 196.0);
                let cap_w = (cap_h * 0.58).clamp(92.0, 118.0);
                let cap_rect = Rect::from_center_size(indicator_center, Vec2::new(cap_w, cap_h));

                paint_monolith_gauge(
                    &painter,
                    cap_rect,
                    fill_ratio,
                    accent,
                    snap.ups_state,
                    pulse,
                );

                paint_hero_percent(
                    &painter,
                    Pos2::new(cap_rect.center().x, cap_rect.center().y - 8.0),
                    &pct_num,
                    36.0,
                    16.0,
                );
                painter.text(
                    Pos2::new(cap_rect.center().x, cap_rect.center().y + 22.0),
                    Align2::CENTER_CENTER,
                    volt_text,
                    FontId::monospace(13.5),
                    TEXT_SECONDARY,
                );
            }
        }

        // Status pill badge centered below indicator
        let badge_y = total_rect.bottom() - 28.0;
        let label = badge_label(snap.ups_state);
        let font = FontId::proportional(12.0);
        let galley = painter.layout_no_wrap(label.to_string(), font, TEXT_PRIMARY);
        let dot_r = 3.5;
        let gap = 8.0;
        let pad_x = 12.0;
        let pad_y = 5.0;
        let content_w = dot_r * 2.0 + gap + galley.size().x;
        let pill_rect = Rect::from_center_size(
            Pos2::new(total_rect.center().x, badge_y),
            Vec2::new(content_w + pad_x * 2.0, galley.size().y + pad_y * 2.0),
        );

        painter.rect(
            pill_rect,
            CornerRadius::same(255),
            SURFACE_SUBTLE,
            Stroke::new(1.0, HAIRLINE),
            StrokeKind::Inside,
        );

        let dot_pos = Pos2::new(pill_rect.left() + pad_x + dot_r, badge_y);
        let dot_glow_alpha = match snap.ups_state {
            UpsState::Charging | UpsState::Critical => (45.0 + pulse * 65.0) as u8,
            _ => 56,
        };
        painter.circle_filled(
            dot_pos,
            dot_r + 3.5,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), dot_glow_alpha),
        );
        painter.circle_filled(dot_pos, dot_r, accent);
        painter.galley(
            Pos2::new(dot_pos.x + dot_r + gap, badge_y - galley.size().y * 0.5),
            galley,
            TEXT_PRIMARY,
        );

        if let Some(err) = &snap.last_error
            && !snap.connected
        {
            painter.text(
                Pos2::new(total_rect.center().x, badge_y + 20.0),
                Align2::CENTER_CENTER,
                truncate_mid(err, 48),
                FontId::proportional(10.5),
                TEXT_MUTED,
            );
        }
    }

    fn render_drawer(&mut self, ui: &mut Ui, ctx: &egui::Context, snap: &UiSnapshot) {
        let header_rect = ui.allocate_space(Vec2::new(ui.available_width(), 42.0)).1;
        ui.painter().rect_filled(header_rect, CornerRadius::ZERO, SURFACE_SUBTLE);

        let header_resp = ui.interact(
            header_rect,
            egui::Id::unique("drawer_toggle"),
            Sense::click(),
        );
        if header_resp.hovered() {
            ui.painter()
                .rect_filled(header_rect, CornerRadius::ZERO, SURFACE_HOVER);
        }

        ui.painter().text(
            Pos2::new(header_rect.left() + 18.0, header_rect.center().y),
            Align2::LEFT_CENTER,
            "EVENT LOG & 24H VOLTAGE",
            FontId::proportional(11.0),
            if header_resp.hovered() {
                TEXT_PRIMARY
            } else {
                TEXT_SECONDARY
            },
        );
        // Vector chevron so it stays razor-sharp at any DPI without relying on font glyphs
        let cx = header_rect.right() - 22.0;
        let cy = header_rect.center().y;
        let chevron_color = if header_resp.hovered() {
            TEXT_PRIMARY
        } else {
            TEXT_MUTED
        };
        let (dy_edge, dy_tip) = if self.drawer_open {
            (2.2_f32, -2.2_f32)
        } else {
            (-2.2_f32, 2.2_f32)
        };
        let stroke = Stroke::new(1.5, chevron_color);
        ui.painter().line_segment(
            [Pos2::new(cx - 4.5, cy + dy_edge), Pos2::new(cx, cy + dy_tip)],
            stroke,
        );
        ui.painter().line_segment(
            [Pos2::new(cx, cy + dy_tip), Pos2::new(cx + 4.5, cy + dy_edge)],
            stroke,
        );
        if header_resp.clicked() {
            self.toggle_drawer(ctx);
        }

        if !self.drawer_open {
            return;
        }

        let body_rect = ui.available_rect_before_wrap();
        ui.painter()
            .rect_filled(body_rect, CornerRadius::ZERO, SURFACE_SUBTLE);

        Frame::NONE
            .fill(SURFACE_SUBTLE)
            .inner_margin(Margin::from(Vec2::new(18.0, 8.0)))
            .show(ui, |ui| {
                render_voltage_plot(ui, &snap.voltage_history);
                ui.add_space(8.0);
                render_event_log(ui, &snap.events);
                ui.add_space(6.0);

                let sep_rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
                ui.painter().line_segment(
                    [
                        Pos2::new(sep_rect.left(), sep_rect.center().y),
                        Pos2::new(sep_rect.right(), sep_rect.center().y),
                    ],
                    Stroke::new(1.0, HAIRLINE),
                );
                ui.add_space(6.0);

                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(format!(
                            "Auto-shutdown <= {AUTO_SHUTDOWN_THRESHOLD_PCT}% (30s)"
                        ))
                        .size(11.5)
                        .color(TEXT_SECONDARY),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let enabled = snap.auto_shutdown_enabled;
                        let lbl = if enabled { "ON" } else { "OFF" };
                        let btn = ui.add(
                            egui::Button::new(
                                RichText::new(lbl)
                                    .size(11.0)
                                    .color(if enabled {
                                        ACCENT_CHARGING
                                    } else {
                                        TEXT_MUTED
                                    })
                                    .monospace(),
                            )
                            .fill(if enabled {
                                Color32::from_rgba_unmultiplied(0x10, 0xB9, 0x81, 24)
                            } else {
                                BG_BLACK
                            })
                            .stroke(Stroke::new(
                                1.0,
                                if enabled { ACCENT_CHARGING } else { HAIRLINE },
                            ))
                            .corner_radius(CornerRadius::same(255)),
                        );
                        if btn.clicked() {
                            let _ = self
                                .cmd_tx
                                .send(PollerCommand::SetAutoShutdown(!enabled));
                        }
                    });
                });
            });
    }

    fn render_shutdown_banner(&self, ui: &mut Ui, secs: i64) {
        let banner_rect = ui.allocate_space(Vec2::new(ui.available_width(), 34.0)).1;
        ui.painter().rect_filled(
            banner_rect,
            CornerRadius::ZERO,
            Color32::from_rgba_unmultiplied(0xEF, 0x44, 0x44, 34),
        );
        ui.painter().line_segment(
            [
                Pos2::new(banner_rect.left(), banner_rect.top()),
                Pos2::new(banner_rect.right(), banner_rect.top()),
            ],
            Stroke::new(1.0, ACCENT_CRITICAL),
        );

        let mut bar_ui = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(banner_rect.shrink2(Vec2::new(16.0, 4.0)))
                .layout(Layout::left_to_right(Align::Center)),
        );
        bar_ui.label(
            RichText::new(format!("Shutting down in {secs}s"))
                .size(12.0)
                .color(ACCENT_CRITICAL)
                .monospace(),
        );
        bar_ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if shutdown_cancel_button(ui).clicked() {
                let _ = self.cmd_tx.send(PollerCommand::CancelShutdown);
            }
        });
    }

    fn render_mini_mode(
        &mut self,
        ui: &mut Ui,
        ctx: &egui::Context,
        snap: &UiSnapshot,
        accent: Color32,
        pulse: f32,
    ) {
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(BG_BLACK).inner_margin(Margin::symmetric(14, 10)))
            .show(ui, |ui| {
                ui.horizontal_centered(|ui| {
                    let (dot_rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    let dot_center = dot_rect.center();
                    let glow_alpha = match snap.ups_state {
                        UpsState::Charging | UpsState::Critical => (45.0 + pulse * 65.0) as u8,
                        _ => 56,
                    };
                    ui.painter().circle_filled(
                        dot_center,
                        6.5,
                        Color32::from_rgba_unmultiplied(
                            accent.r(),
                            accent.g(),
                            accent.b(),
                            glow_alpha,
                        ),
                    );
                    ui.painter().circle_filled(dot_center, 3.8, accent);

                    ui.add_space(4.0);

                    let pct = if snap.connected {
                        format!("{:>3}%", snap.battery_percent)
                    } else {
                        " --%".to_string()
                    };
                    ui.label(RichText::new(pct).size(18.0).color(TEXT_PRIMARY).monospace());

                    ui.add_space(6.0);

                    if let Some(secs) = snap.shutdown_remaining_secs {
                        ui.label(
                            RichText::new(format!("{secs}s"))
                                .size(13.0)
                                .color(ACCENT_CRITICAL)
                                .monospace(),
                        );

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if shutdown_cancel_button(ui).clicked() {
                                let _ = self.cmd_tx.send(PollerCommand::CancelShutdown);
                            }
                        });
                    } else {
                        let volt = match snap.battery_voltage {
                            Some(v) if snap.connected => format!("{v:.1} V"),
                            _ => "--.- V".to_string(),
                        };
                        ui.label(RichText::new(volt).size(12.0).color(TEXT_MUTED).monospace());

                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            let expand = ui.add(
                                egui::Button::new(
                                    RichText::new("Expand").size(11.0).color(TEXT_MUTED),
                                )
                                .fill(Color32::TRANSPARENT)
                                .stroke(Stroke::new(1.0, HAIRLINE))
                                .corner_radius(CornerRadius::same(6)),
                            );
                            if expand.clicked() {
                                self.toggle_mini_mode(ctx);
                            }
                        });
                    }
                });
            });
    }
}

fn shutdown_cancel_button(ui: &mut Ui) -> egui::Response {
    ui.add(
        egui::Button::new(RichText::new("Cancel").size(11.0).color(TEXT_PRIMARY))
            .fill(Color32::from_rgba_unmultiplied(0xEF, 0x44, 0x44, 70))
            .stroke(Stroke::new(1.0, ACCENT_CRITICAL))
            .corner_radius(CornerRadius::same(4)),
    )
}

fn segmented_pill_btn(ui: &mut Ui, label: &str, active: bool) -> egui::Response {
    let text = RichText::new(label).size(11.0).color(if active {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    });
    ui.add(
        egui::Button::new(text)
            .fill(if active {
                Color32::from_rgb(0x27, 0x27, 0x2A)
            } else {
                Color32::TRANSPARENT
            })
            .stroke(Stroke::NONE)
            .corner_radius(CornerRadius::same(255)),
    )
}

fn badge_label(state: UpsState) -> &'static str {
    match state {
        UpsState::Online => "Online · Normal",
        UpsState::Charging => "Charging",
        UpsState::OnBattery => "On Battery",
        UpsState::Avr => "AVR Active",
        UpsState::Critical => "Critical",
        UpsState::Disconnected => "Disconnected",
    }
}

fn state_accent(state: UpsState) -> Color32 {
    match state {
        UpsState::Online => ACCENT_ONLINE,
        UpsState::Charging => ACCENT_CHARGING,
        UpsState::OnBattery => ACCENT_ON_BATTERY,
        UpsState::Avr => ACCENT_AVR,
        UpsState::Critical => ACCENT_CRITICAL,
        UpsState::Disconnected => ACCENT_DISCONNECTED,
    }
}

fn paint_hairline_h(ui: &mut Ui) {
    let rect = ui.allocate_space(Vec2::new(ui.available_width(), 1.0)).1;
    ui.painter().line_segment(
        [
            Pos2::new(rect.left(), rect.center().y),
            Pos2::new(rect.right(), rect.center().y),
        ],
        Stroke::new(1.0, HAIRLINE),
    );
}

fn paint_ambient_glow(
    painter: &Painter,
    center: Pos2,
    state: UpsState,
    accent: Color32,
    pulse: f32,
) {
    let base_alpha = match state {
        UpsState::Online => 12.0,
        UpsState::Charging => 14.0 + pulse * 14.0,
        UpsState::OnBattery | UpsState::Avr => 18.0,
        UpsState::Critical => 14.0 + pulse * 22.0,
        UpsState::Disconnected => 7.0,
    };

    for (radius, weight) in [(135.0, 0.25), (105.0, 0.45), (75.0, 0.70)] {
        let a = (base_alpha * weight).round().clamp(1.0, 60.0) as u8;
        painter.circle_filled(
            center,
            radius,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a),
        );
    }
}

fn paint_hero_percent(
    painter: &Painter,
    center: Pos2,
    num_str: &str,
    num_size: f32,
    pct_size: f32,
) {
    let mut job = egui::text::LayoutJob::default();
    job.append(
        num_str,
        0.0,
        egui::TextFormat {
            font_id: FontId::monospace(num_size),
            color: TEXT_PRIMARY,
            ..Default::default()
        },
    );
    job.append(
        "%",
        2.0,
        egui::TextFormat {
            font_id: FontId::proportional(pct_size),
            color: TEXT_MUTED,
            valign: Align::BOTTOM,
            ..Default::default()
        },
    );
    let galley = painter.layout_job(job);
    painter.galley(
        Pos2::new(center.x - galley.size().x * 0.5, center.y - galley.size().y * 0.5),
        galley,
        TEXT_PRIMARY,
    );
}

fn paint_ring_gauge(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    fill_ratio: f32,
    accent: Color32,
    state: UpsState,
    pulse: f32,
) {
    // Open-bottom 270 deg radial arc: 135 deg (bottom-left) clockwise to 405 deg (bottom-right).
    let start_deg: f32 = 135.0;
    let total_sweep_deg: f32 = 270.0;
    let stroke_w = 8.0;
    let segments = 96usize;

    let arc_points = |ratio: f32| -> Vec<Pos2> {
        let steps = ((segments as f32) * ratio).round().max(1.0) as usize;
        (0..=steps)
            .map(|i| {
                let t = (i as f32) / (steps as f32);
                let angle = (start_deg + t * total_sweep_deg * ratio).to_radians();
                Pos2::new(center.x + radius * angle.cos(), center.y + radius * angle.sin())
            })
            .collect()
    };

    // Dark track with rounded caps
    let track_pts = arc_points(1.0);
    if let (Some(&first), Some(&last)) = (track_pts.first(), track_pts.last()) {
        painter.add(egui::Shape::line(track_pts, Stroke::new(stroke_w, TRACK_DARK)));
        painter.circle_filled(first, stroke_w * 0.5, TRACK_DARK);
        painter.circle_filled(last, stroke_w * 0.5, TRACK_DARK);
    }

    if fill_ratio <= 0.005 {
        return;
    }

    // Soft diffused glow along the active arc (matching OLED halo in reference screenshots)
    let fill_pts = arc_points(fill_ratio);
    let glow_boost = match state {
        UpsState::Charging | UpsState::Critical => pulse * 20.0,
        _ => 0.0,
    };
    for (extra_w, base_a) in [(16.0, 10.0), (10.0, 20.0), (5.0, 34.0)] {
        let a = (base_a + glow_boost).round().clamp(1.0, 90.0) as u8;
        painter.add(egui::Shape::line(
            fill_pts.clone(),
            Stroke::new(
                stroke_w + extra_w,
                Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), a),
            ),
        ));
    }

    // Main active arc
    let tip = *fill_pts.last().unwrap_or(&center);
    painter.add(egui::Shape::line(fill_pts, Stroke::new(stroke_w, accent)));

    let start_angle = start_deg.to_radians();
    let start_pos = Pos2::new(
        center.x + radius * start_angle.cos(),
        center.y + radius * start_angle.sin(),
    );
    painter.circle_filled(start_pos, stroke_w * 0.5, accent);

    let tip_glow_alpha = match state {
        UpsState::Charging | UpsState::Critical => (48.0 + pulse * 68.0) as u8,
        _ => 42,
    };
    painter.circle_filled(
        tip,
        stroke_w * 1.25,
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), tip_glow_alpha),
    );
    painter.circle_filled(tip, stroke_w * 0.5, accent);
}

fn paint_monolith_gauge(
    painter: &Painter,
    rect: Rect,
    fill_ratio: f32,
    accent: Color32,
    state: UpsState,
    pulse: f32,
) {
    let rounding = CornerRadius::same(28);
    painter.rect(
        rect,
        rounding,
        SURFACE_SUBTLE,
        Stroke::new(1.0, HAIRLINE),
        StrokeKind::Inside,
    );

    if fill_ratio <= 0.005 {
        return;
    }

    let inner = rect.shrink(1.0);
    let fill_h = inner.height() * fill_ratio;
    let fill_top = inner.bottom() - fill_h;
    let clip_rect = Rect::from_min_max(Pos2::new(inner.left(), fill_top), inner.max);

    let fill_alpha = match state {
        UpsState::Charging | UpsState::Critical => (42.0 + pulse * 34.0) as u8,
        _ => 58,
    };
    let fill_color = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), fill_alpha);

    let clipped = painter.with_clip_rect(clip_rect);
    clipped.rect_filled(inner, CornerRadius::same(27), fill_color);

    // Subtle horizontal level line + soft glow inside capsule clip
    let line_y = fill_top.clamp(inner.top() + 2.0, inner.bottom() - 2.0);
    let capsule_clip = painter.with_clip_rect(inner);
    let line_glow_a = match state {
        UpsState::Charging | UpsState::Critical => (32.0 + pulse * 48.0) as u8,
        _ => 38,
    };
    capsule_clip.line_segment(
        [
            Pos2::new(inner.left(), line_y),
            Pos2::new(inner.right(), line_y),
        ],
        Stroke::new(
            6.0,
            Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), line_glow_a),
        ),
    );
    capsule_clip.line_segment(
        [
            Pos2::new(inner.left(), line_y),
            Pos2::new(inner.right(), line_y),
        ],
        Stroke::new(2.0, accent),
    );
}

fn render_metric_grid(ui: &mut Ui, snap: &UiSnapshot) {
    let grid_rect = ui.available_rect_before_wrap();
    ui.allocate_space(grid_rect.size());
    let painter = ui.painter_at(grid_rect);

    let mid_x = grid_rect.center().x;
    let mid_y = grid_rect.center().y;

    // 1px #1F1F23 hairlines dividing 2x2 grid
    painter.line_segment(
        [Pos2::new(mid_x, grid_rect.top()), Pos2::new(mid_x, grid_rect.bottom())],
        Stroke::new(1.0, HAIRLINE),
    );
    painter.line_segment(
        [Pos2::new(grid_rect.left(), mid_y), Pos2::new(grid_rect.right(), mid_y)],
        Stroke::new(1.0, HAIRLINE),
    );

    let cells = [
        Rect::from_min_max(grid_rect.min, Pos2::new(mid_x, mid_y)),
        Rect::from_min_max(Pos2::new(mid_x, grid_rect.top()), Pos2::new(grid_rect.right(), mid_y)),
        Rect::from_min_max(Pos2::new(grid_rect.left(), mid_y), Pos2::new(mid_x, grid_rect.bottom())),
        Rect::from_min_max(Pos2::new(mid_x, mid_y), grid_rect.max),
    ];

    // 1. Load
    {
        let r = cells[0].shrink2(Vec2::new(18.0, 12.0));
        painter.text(r.left_top(), Align2::LEFT_TOP, "LOAD", FontId::proportional(10.5), TEXT_MUTED);

        let load_val = snap.load_percent.filter(|_| snap.connected);
        let load_str = load_val.map_or_else(|| "--%".to_string(), |l| format!("{l}%"));
        let load_color = match load_val {
            Some(l) if l > 85 => ACCENT_CRITICAL,
            Some(l) if l > 70 => ACCENT_ON_BATTERY,
            _ => TEXT_PRIMARY,
        };
        painter.text(
            Pos2::new(r.left(), r.top() + 17.0),
            Align2::LEFT_TOP,
            load_str,
            FontId::monospace(16.0),
            load_color,
        );

        let bar_rect = Rect::from_min_size(
            Pos2::new(r.left(), r.bottom() - 4.0),
            Vec2::new(r.width(), 3.0),
        );
        painter.rect_filled(bar_rect, CornerRadius::same(2), TRACK_DARK);
        if let Some(l) = load_val {
            let ratio = (l as f32 / 100.0).clamp(0.0, 1.0);
            if ratio > 0.0 {
                let fill_rect = Rect::from_min_size(
                    bar_rect.min,
                    Vec2::new(bar_rect.width() * ratio, bar_rect.height()),
                );
                let bar_color = if l > 85 {
                    ACCENT_CRITICAL
                } else if l > 70 {
                    ACCENT_ON_BATTERY
                } else {
                    ACCENT_ONLINE
                };
                painter.rect_filled(fill_rect, CornerRadius::same(2), bar_color);
            }
        }
    }

    // 2. Voltage (Input -> Output)
    {
        let r = cells[1].shrink2(Vec2::new(18.0, 12.0));
        painter.text(
            r.left_top(),
            Align2::LEFT_TOP,
            "VOLTAGE",
            FontId::proportional(10.5),
            TEXT_MUTED,
        );
        let (in_s, out_s) = match (snap.input_voltage, snap.output_voltage) {
            (Some(inv), Some(outv)) if snap.connected => {
                (format!("{inv:.1}V"), format!("{outv:.1}V"))
            }
            _ => ("--.-V".to_string(), "--.-V".to_string()),
        };
        let mut job = egui::text::LayoutJob::default();
        job.append(
            &in_s,
            0.0,
            egui::TextFormat {
                font_id: FontId::monospace(14.0),
                color: TEXT_PRIMARY,
                ..Default::default()
            },
        );
        job.append(
            " → ",
            0.0,
            egui::TextFormat {
                font_id: FontId::proportional(12.0),
                color: TEXT_MUTED,
                ..Default::default()
            },
        );
        job.append(
            &out_s,
            0.0,
            egui::TextFormat {
                font_id: FontId::monospace(14.0),
                color: TEXT_PRIMARY,
                ..Default::default()
            },
        );
        let galley = painter.layout_job(job);
        painter.galley(Pos2::new(r.left(), r.top() + 19.0), galley, TEXT_PRIMARY);
        painter.text(
            Pos2::new(r.left(), r.bottom() + 1.0),
            Align2::LEFT_BOTTOM,
            "Input → Output",
            FontId::proportional(10.5),
            TEXT_MUTED,
        );
    }

    // 3. Frequency
    {
        let r = cells[2].shrink2(Vec2::new(18.0, 12.0));
        painter.text(
            r.left_top(),
            Align2::LEFT_TOP,
            "FREQUENCY",
            FontId::proportional(10.5),
            TEXT_MUTED,
        );
        let f_str = snap
            .frequency_hz
            .filter(|_| snap.connected)
            .map_or_else(|| "--.- Hz".to_string(), |f| format!("{f:.1} Hz"));
        painter.text(
            Pos2::new(r.left(), r.top() + 19.0),
            Align2::LEFT_TOP,
            f_str,
            FontId::monospace(16.0),
            TEXT_PRIMARY,
        );
        let sync_label = if !snap.connected {
            "Offline"
        } else if snap.utility_fail {
            "Inverter"
        } else {
            "Line Sync"
        };
        painter.text(
            Pos2::new(r.left(), r.bottom() + 1.0),
            Align2::LEFT_BOTTOM,
            sync_label,
            FontId::proportional(10.5),
            TEXT_MUTED,
        );
    }

    // 4. UPS Temp
    {
        let r = cells[3].shrink2(Vec2::new(18.0, 12.0));
        painter.text(
            r.left_top(),
            Align2::LEFT_TOP,
            "UPS TEMP",
            FontId::proportional(10.5),
            TEXT_MUTED,
        );
        let temp_val = snap.temperature_c.filter(|_| snap.connected);
        let temp_str = temp_val.map_or_else(|| "--.-°C".to_string(), |t| format!("{t:.1}°C"));
        let temp_color = match temp_val {
            Some(t) if t >= 55.0 => ACCENT_CRITICAL,
            Some(t) if t >= 45.0 => ACCENT_ON_BATTERY,
            Some(_) => TEXT_PRIMARY,
            None => TEXT_MUTED,
        };
        painter.text(
            Pos2::new(r.left(), r.top() + 19.0),
            Align2::LEFT_TOP,
            temp_str,
            FontId::monospace(16.0),
            temp_color,
        );
        let temp_note = match temp_val {
            Some(t) if t >= 55.0 => "Critical",
            Some(t) if t >= 45.0 => "Warm",
            Some(_) => "Nominal",
            None => "Unavailable",
        };
        painter.text(
            Pos2::new(r.left(), r.bottom() + 1.0),
            Align2::LEFT_BOTTOM,
            temp_note,
            FontId::proportional(10.5),
            TEXT_MUTED,
        );
    }
}

fn render_voltage_plot(ui: &mut Ui, samples: &[VoltageSample]) {
    Frame::NONE
        .fill(BG_BLACK)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new("24h Voltage (V)").size(11.0).color(TEXT_MUTED));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(RichText::new("Out").size(11.0).color(TEXT_MUTED));
                    let (r_out, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(r_out.center(), 3.0, ACCENT_ONLINE);
                    ui.add_space(6.0);
                    ui.label(RichText::new("In").size(11.0).color(TEXT_MUTED));
                    let (r_in, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                    ui.painter().circle_filled(r_in.center(), 3.0, ACCENT_AVR);
                });
            });

            ui.add_space(4.0);

            let (plot_rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), 72.0), Sense::hover());
            let painter = ui.painter_at(plot_rect);

            if samples.len() < 2 {
                painter.text(
                    plot_rect.center(),
                    Align2::CENTER_CENTER,
                    "Waiting for voltage samples...",
                    FontId::proportional(11.0),
                    TEXT_MUTED,
                );
                return;
            }

            let inner = plot_rect.shrink2(Vec2::new(34.0, 6.0));

            let mut min_v = f32::INFINITY;
            let mut max_v = f32::NEG_INFINITY;
            for s in samples {
                min_v = min_v.min(s.input_voltage).min(s.output_voltage);
                max_v = max_v.max(s.input_voltage).max(s.output_voltage);
            }
            if (max_v - min_v).abs() < 6.0 {
                let mid = (max_v + min_v) * 0.5;
                min_v = (mid - 5.0).max(0.0);
                max_v = mid + 5.0;
            } else {
                min_v = (min_v - 3.0).max(0.0);
                max_v += 3.0;
            }

            for frac in [0.0_f32, 0.5, 1.0] {
                let y = inner.bottom() - frac * inner.height();
                painter.add(egui::Shape::dashed_line(
                    &[Pos2::new(inner.left(), y), Pos2::new(inner.right(), y)],
                    Stroke::new(1.0, HAIRLINE),
                    3.0,
                    3.0,
                ));
            }

            painter.text(
                Pos2::new(plot_rect.left(), inner.top()),
                Align2::LEFT_TOP,
                format!("{max_v:.0}V"),
                FontId::monospace(9.5),
                TEXT_MUTED,
            );
            painter.text(
                Pos2::new(plot_rect.left(), inner.bottom()),
                Align2::LEFT_BOTTOM,
                format!("{min_v:.0}V"),
                FontId::monospace(9.5),
                TEXT_MUTED,
            );

            let t_start = samples.first().unwrap().timestamp.timestamp() as f64;
            let t_end = samples.last().unwrap().timestamp.timestamp() as f64;
            let t_span = (t_end - t_start).max(1.0);
            let v_span = (max_v - min_v).max(1.0);

            let to_pos = |t_sec: i64, v: f32| -> Pos2 {
                let x_norm = ((t_sec as f64 - t_start) / t_span).clamp(0.0, 1.0) as f32;
                let y_norm = ((v - min_v) / v_span).clamp(0.0, 1.0);
                Pos2::new(
                    inner.left() + x_norm * inner.width(),
                    inner.bottom() - y_norm * inner.height(),
                )
            };

            let buckets = (inner.width().round() as usize).clamp(64, 512);
            let input_pts = downsample_minmax(
                samples,
                t_start,
                t_span,
                buckets,
                |s| s.input_voltage,
                to_pos,
            );
            let output_pts = downsample_minmax(
                samples,
                t_start,
                t_span,
                buckets,
                |s| s.output_voltage,
                to_pos,
            );

            painter.add(egui::Shape::line(input_pts, Stroke::new(1.6, ACCENT_AVR)));
            painter.add(egui::Shape::line(
                output_pts,
                Stroke::new(
                    1.4,
                    Color32::from_rgba_unmultiplied(
                        ACCENT_ONLINE.r(),
                        ACCENT_ONLINE.g(),
                        ACCENT_ONLINE.b(),
                        215,
                    ),
                ),
            ));
        });
}

fn render_event_log(ui: &mut Ui, events: &[crate::state::EventEntry]) {
    let max_h = (ui.available_height() - 34.0 - 16.0).max(24.0);
    Frame::NONE
        .fill(BG_BLACK)
        .stroke(Stroke::new(1.0, HAIRLINE))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), max_h),
                Layout::top_down(Align::Min),
                |ui| {
                    ScrollArea::vertical()
                        .max_height(max_h)
                        .auto_shrink([false, false])
                        .stick_to_bottom(true)
                        .show(ui, |ui| {
                            if events.is_empty() {
                                ui.label(
                                    RichText::new("No state transitions recorded yet.")
                                        .size(11.5)
                                        .color(TEXT_MUTED),
                                );
                                return;
                            }
                            for (idx, ev) in events.iter().enumerate() {
                                ui.horizontal(|ui| {
                                    let time_w = 56.0;
                                    let spacing = ui.spacing().item_spacing.x;
                                    let msg_w = (ui.available_width() - time_w - 10.0 - spacing * 2.0)
                                        .max(40.0);
                                    let (r, _) =
                                        ui.allocate_exact_size(Vec2::splat(10.0), Sense::hover());
                                    ui.painter().circle_filled(
                                        r.center(),
                                        2.8,
                                        state_accent(ev.state),
                                    );
                                    ui.allocate_ui_with_layout(
                                        Vec2::new(msg_w, 16.0),
                                        Layout::left_to_right(Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    RichText::new(&ev.message)
                                                        .size(12.0)
                                                        .color(TEXT_SECONDARY),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(
                                                ev.timestamp.format("%H:%M:%S").to_string(),
                                            )
                                            .size(11.0)
                                            .color(TEXT_MUTED)
                                            .monospace(),
                                        );
                                    });
                                });
                                if idx + 1 < events.len() {
                                    let rect = ui
                                        .allocate_space(Vec2::new(ui.available_width(), 1.0))
                                        .1;
                                    ui.painter().line_segment(
                                        [
                                            Pos2::new(rect.left(), rect.center().y),
                                            Pos2::new(rect.right(), rect.center().y),
                                        ],
                                        Stroke::new(
                                            1.0,
                                            Color32::from_rgba_unmultiplied(0x1F, 0x1F, 0x23, 128),
                                        ),
                                    );
                                }
                            }
                        });
                },
            );
        });
}

fn downsample_minmax(
    samples: &[VoltageSample],
    t_start: f64,
    t_span: f64,
    buckets: usize,
    extract: impl Fn(&VoltageSample) -> f32,
    to_pos: impl Fn(i64, f32) -> Pos2,
) -> Vec<Pos2> {
    if buckets < 2 || samples.len() <= buckets * 2 {
        return samples
            .iter()
            .map(|s| to_pos(s.timestamp.timestamp(), extract(s)))
            .collect();
    }
    let mut per_bucket: Vec<Option<(usize, f32, usize, f32)>> = vec![None; buckets];
    for (idx, s) in samples.iter().enumerate() {
        let t = s.timestamp.timestamp() as f64;
        let b = ((((t - t_start) / t_span).clamp(0.0, 1.0) * (buckets - 1) as f64) as usize)
            .min(buckets - 1);
        let v = extract(s);
        per_bucket[b] = match per_bucket[b] {
            None => Some((idx, v, idx, v)),
            Some((min_i, min_v, max_i, max_v)) => Some((
                if v < min_v { idx } else { min_i },
                min_v.min(v),
                if v > max_v { idx } else { max_i },
                max_v.max(v),
            )),
        };
    }
    let mut out = Vec::with_capacity(buckets * 2);
    for (min_i, min_v, max_i, max_v) in per_bucket.into_iter().flatten() {
        if min_i == max_i {
            out.push(to_pos(samples[min_i].timestamp.timestamp(), min_v));
        } else if min_i < max_i {
            out.push(to_pos(samples[min_i].timestamp.timestamp(), min_v));
            out.push(to_pos(samples[max_i].timestamp.timestamp(), max_v));
        } else {
            out.push(to_pos(samples[max_i].timestamp.timestamp(), max_v));
            out.push(to_pos(samples[min_i].timestamp.timestamp(), min_v));
        }
    }
    out
}

fn truncate_mid(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let prefix: String = s.chars().take(max_chars.saturating_sub(3)).collect();
    format!("{prefix}...")
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn downsample_minmax_preserves_spikes_and_bounds_points() {
        let t0 = Local.with_ymd_and_hms(2026, 12, 14, 0, 0, 0).unwrap();
        let mut samples = Vec::with_capacity(1000);
        for i in 0..1000 {
            let v = if i == 250 {
                180.0
            } else if i == 251 {
                245.0
            } else {
                220.0
            };
            samples.push(VoltageSample {
                timestamp: t0 + chrono::Duration::seconds(i * 5),
                input_voltage: v,
                output_voltage: 220.0,
            });
        }

        let t_start = samples.first().unwrap().timestamp.timestamp() as f64;
        let t_end = samples.last().unwrap().timestamp.timestamp() as f64;
        let pts = downsample_minmax(
            &samples,
            t_start,
            t_end - t_start,
            100,
            |s| s.input_voltage,
            |ts, v| Pos2::new((ts as f64 - t_start) as f32, v),
        );

        assert!(pts.len() <= 200);
        assert!(pts.iter().any(|p| (p.y - 180.0).abs() < 0.01));
        assert!(pts.iter().any(|p| (p.y - 245.0).abs() < 0.01));
    }
}
