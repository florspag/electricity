//! The trading screen: controls, live P&L, order book ladder, charts and event feed.

use eframe::egui::{
    self, Align, CentralPanel, Color32, ComboBox, DragValue, Grid, Layout, Panel, ProgressBar, RichText, ScrollArea,
    Slider, Ui, Vec2b,
};
use egui_plot::{Bar, BarChart, GridMark, HLine, Legend, Line, MarkerShape, Plot, Points, VLine};

use electricity::intraday::robot::risk::RiskLimits;
use electricity::intraday::scenario::{Scenario, delivery_start};
use electricity::intraday::session::{FailureConfig, Session, SessionConfig};
use electricity::intraday::{Minute, PRODUCTS, Side, eur, mw, product_label};

use crate::history::{History, Kind};

const GREEN: Color32 = Color32::from_rgb(80, 200, 120);
const RED: Color32 = Color32::from_rgb(235, 90, 80);
const BLUE: Color32 = Color32::from_rgb(90, 160, 240);
const ORANGE: Color32 = Color32::from_rgb(245, 166, 35);
const GREY: Color32 = Color32::from_rgb(150, 150, 150);
const YELLOW: Color32 = Color32::from_rgb(240, 210, 80);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Portfolio,
    Product,
    Settlement,
}

#[derive(Clone)]
struct Settings {
    seed: u64,
    capacity: f64,
    penalty: f64,
    lost_ack_prob: f64,
    scheduled_failures: bool,
}

impl Settings {
    fn session_config(&self) -> SessionConfig {
        let mut cfg = SessionConfig::default();
        cfg.scenario.seed = self.seed;
        cfg.scenario.capacity_mw = self.capacity;
        cfg.scenario.imbalance_penalty = self.penalty;
        cfg.risk = RiskLimits::for_capacity(self.capacity);
        cfg.failures = if self.scheduled_failures { FailureConfig::demo() } else { FailureConfig::default() };
        cfg.failures.lost_ack_prob = self.lost_ack_prob;
        cfg
    }
}

pub struct TradingApp {
    settings: Settings,
    session: Session,
    history: History,
    playing: bool,
    fast_forward: bool,
    /// Simulated minutes per real second.
    speed: f64,
    carry: f64,
    tab: Tab,
    product: usize,
    reveal_actual: bool,
    show: [bool; 4],
}

impl TradingApp {
    /// `params` is a URL query string such as `at=16:30&tab=product&product=72`:
    /// fast-forward to a time of the delivery day (or `end`), then open a view.
    pub fn new(_cc: &eframe::CreationContext<'_>, params: &str) -> Self {
        let settings = Settings { seed: 7, capacity: 100.0, penalty: 25.0, lost_ack_prob: 0.01, scheduled_failures: true };
        let session = Session::new(settings.session_config());
        let mut history = History::new();
        history.scan_journal(&session);
        Self {
            settings,
            session,
            history,
            playing: true,
            fast_forward: false,
            speed: 20.0,
            carry: 0.0,
            tab: Tab::Portfolio,
            product: 72,
            reveal_actual: false,
            show: [true, false, true, true],
        }
        .with_params(params)
    }

    fn with_params(mut self, params: &str) -> Self {
        for (key, value) in params.trim_start_matches('?').split('&').filter_map(|kv| kv.split_once('=')) {
            match key {
                "at" if value == "end" => {
                    while self.step_once() {}
                    self.tab = Tab::Settlement;
                    self.reveal_actual = true;
                }
                "at" => {
                    if let Some(target) = Scenario::minute_of(value) {
                        while self.session.now() < target && self.step_once() {}
                    }
                }
                "product" => {
                    if let Ok(p) = value.parse::<usize>() {
                        self.product = p.min(PRODUCTS - 1);
                    }
                }
                "tab" => {
                    self.tab = match value {
                        "product" => Tab::Product,
                        "settlement" if self.session.is_finished() => Tab::Settlement,
                        _ => Tab::Portfolio,
                    }
                }
                "paused" => self.playing = false,
                _ => {}
            }
        }
        self
    }

    fn restart(&mut self) {
        self.session = Session::new(self.settings.session_config());
        self.history = History::new();
        self.history.scan_journal(&self.session);
        self.carry = 0.0;
        self.fast_forward = false;
        self.reveal_actual = false;
        if self.tab == Tab::Settlement {
            self.tab = Tab::Portfolio;
        }
    }

    fn step_once(&mut self) -> bool {
        let t = self.session.now();
        if self.session.step() {
            self.history.record(&self.session, t);
            true
        } else {
            self.history.scan_journal(&self.session);
            false
        }
    }

    fn advance(&mut self, dt: f64) {
        if self.session.is_finished() {
            self.playing = false;
            self.fast_forward = false;
            return;
        }
        let steps = if self.fast_forward {
            30
        } else if self.playing {
            self.carry += dt.min(0.1) * self.speed;
            let n = self.carry.floor();
            self.carry -= n;
            n as usize
        } else {
            0
        };
        for _ in 0..steps {
            if !self.step_once() {
                self.tab = Tab::Settlement;
                self.reveal_actual = true;
                break;
            }
        }
    }

    fn clock(&self, m: Minute) -> String {
        let ts = self.session.sc.timestamp(m);
        let day = if ts.date() == self.session.sc.cfg.delivery_day { "D  " } else { "D-1" };
        format!("{day} {}", ts.format("%H:%M"))
    }

    // ------------------------------------------------------------------ top bar

    fn toolbar(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("⚡ Intraday wind-hedging robot").strong());
            ui.separator();
            let now = self.session.now();
            ui.label(RichText::new(self.clock(now)).monospace().size(18.0).color(Color32::WHITE));
            let progress = now as f32 / self.session.sc.end_minute() as f32;
            ui.add(ProgressBar::new(progress).desired_width(140.0).show_percentage());
            ui.separator();

            let finished = self.session.is_finished();
            ui.add_enabled_ui(!finished, |ui| {
                let label = if self.playing { "⏸ Pause" } else { "▶ Play" };
                if ui.button(label).on_hover_text("Space").clicked() {
                    self.playing = !self.playing;
                }
                if ui.button("+1 min").clicked() {
                    self.step_once();
                }
                if ui.button("+1 h").clicked() {
                    for _ in 0..60 {
                        self.step_once();
                    }
                }
                if ui.button("⏭ To end").clicked() {
                    self.fast_forward = true;
                }
            });
            if ui.button("🔄 Restart").clicked() {
                self.restart();
            }
            ui.add(Slider::new(&mut self.speed, 1.0..=240.0).logarithmic(true).suffix(" min/s"));
            ui.separator();

            ui.add_enabled_ui(!finished, |ui| {
                let killed = self.session.robot.risk.kill_reason().is_some();
                let kill = egui::Button::new(RichText::new("⛔ KILL SWITCH").strong().color(Color32::WHITE))
                    .fill(if killed { Color32::from_rgb(90, 30, 30) } else { Color32::from_rgb(170, 30, 30) });
                if ui.add_enabled(!killed, kill).on_hover_text("Cancel all orders and stop trading").clicked() {
                    self.session.kill("manual kill switch (operator)");
                    self.history.scan_journal(&self.session);
                }
                if ui.button("🐛 Fat finger").on_hover_text("Next order is sent with a 10x price").clicked() {
                    self.session.inject_fat_finger();
                }
                let connected = self.session.robot.is_connected();
                let label = if connected { "🔌 Disconnect" } else { "🔗 Reconnect" };
                if ui.button(label).on_hover_text("Drop or restore the exchange session").clicked() {
                    self.session.set_connected(!connected);
                    self.history.scan_journal(&self.session);
                }
            });

            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let (text, color) = if finished {
                    ("SETTLED", BLUE)
                } else if self.session.robot.risk.kill_reason().is_some() {
                    ("KILLED", RED)
                } else if !self.session.robot.is_connected() {
                    ("DISCONNECTED", ORANGE)
                } else {
                    ("TRADING", GREEN)
                };
                ui.label(RichText::new(text).strong().color(color));
            });
        });
    }

    // ------------------------------------------------------------------ sidebar

    fn sidebar(&mut self, ui: &mut Ui) {
        ScrollArea::vertical().show(ui, |ui| {
            ui.heading("P&L");
            let pos = &self.session.robot.positions;
            let mtm = self.history.mtm.last().map_or(0.0, |p| p[1]);
            Grid::new("pnl").num_columns(2).striped(true).show(ui, |ui| {
                money_row(ui, "Day-ahead sales", pos.da_revenue());
                money_row(ui, "Intraday cash", pos.intraday_cash());
                money_row(ui, "Intraday MtM", mtm);
                if let Some(r) = self.session.report() {
                    money_row(ui, "Imbalance", r.imbalance_cash);
                    money_row(ui, "Total", r.total);
                    money_row(ui, "Without robot", r.no_robot_total);
                    money_row(ui, "Robot value", r.total - r.no_robot_total);
                }
            });

            ui.add_space(8.0);
            ui.heading("Execution & safety");
            let stats = self.session.robot.gateway.stats;
            let fills = self.history.fills.iter().map(Vec::len).sum::<usize>();
            Grid::new("stats").num_columns(2).striped(true).show(ui, |ui| {
                count_row(ui, "Orders sent", stats.sent, None);
                count_row(ui, "Fills", fills, None);
                count_row(ui, "Cancels", stats.cancels, None);
                count_row(ui, "Lost acks", stats.ack_timeouts, None);
                count_row(ui, "Recovered by ClOrdId", stats.recovered, Some(GREEN));
                count_row(ui, "Pre-trade rejects", self.session.robot.risk.rejects, Some(ORANGE));
                count_row(ui, "Exchange rejects", stats.rejected, Some(RED));
                count_row(ui, "Market trades", self.session.ex.tape().len(), None);
            });
            if let Some(reason) = self.session.robot.risk.kill_reason() {
                ui.colored_label(RED, format!("Kill switch: {reason}"));
            }

            ui.add_space(8.0);
            ui.heading("Product");
            let selected = self.product;
            ComboBox::from_id_salt("product")
                .selected_text(format!("{}  (#{selected})", product_label(selected)))
                .show_ui(ui, |ui| {
                    for p in 0..PRODUCTS {
                        ui.selectable_value(&mut self.product, p, product_label(p));
                    }
                });
            if ui.button("Open product view").clicked() {
                self.tab = Tab::Product;
            }

            ui.add_space(8.0);
            ui.collapsing("Scenario settings", |ui| {
                Grid::new("settings").num_columns(2).show(ui, |ui| {
                    ui.label("Seed");
                    ui.add(DragValue::new(&mut self.settings.seed));
                    ui.end_row();
                    ui.label("Capacity (MW)");
                    ui.add(DragValue::new(&mut self.settings.capacity).range(10.0..=1000.0).speed(5.0));
                    ui.end_row();
                    ui.label("Imbalance penalty");
                    ui.add(DragValue::new(&mut self.settings.penalty).range(0.0..=200.0).suffix(" €/MWh"));
                    ui.end_row();
                    ui.label("Lost-ack probability");
                    ui.add(Slider::new(&mut self.settings.lost_ack_prob, 0.0..=0.2));
                    ui.end_row();
                });
                ui.checkbox(&mut self.settings.scheduled_failures, "Scheduled failures (11:00 fat finger, 16:00 disconnect)");
                if ui.button("Apply & restart").clicked() {
                    self.restart();
                }
            });

            ui.add_space(8.0);
            ui.collapsing("How to read this", |ui| {
                ui.label(
                    "The farm sold its day-ahead forecast. Every hour a new forecast arrives; the robot trades \
                     each quarter-hour product on the intraday order book so that what it has sold matches \
                     the forecast, until gate closure 30 min before delivery. Whatever gap remains is settled \
                     at the penalising imbalance price.",
                );
            });
        });
    }

    // ------------------------------------------------------------------ main views

    fn main_view(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.selectable_value(&mut self.tab, Tab::Portfolio, "📊 Portfolio");
            ui.selectable_value(&mut self.tab, Tab::Product, format!("📈 Product {}", product_label(self.product)));
            ui.add_enabled_ui(self.session.is_finished(), |ui| {
                ui.selectable_value(&mut self.tab, Tab::Settlement, "🧾 Settlement");
            });
        });
        ui.separator();
        match self.tab {
            Tab::Portfolio => self.portfolio_view(ui),
            Tab::Product => self.product_view(ui),
            Tab::Settlement => self.settlement_view(ui),
        }
    }

    fn portfolio_view(&mut self, ui: &mut Ui) {
        let s = &self.session;
        let now = s.now();
        let open = (0..PRODUCTS).filter(|&p| now < s.sc.gate_closure(p)).count();
        let pos = &s.robot.positions.products;
        let sum = |f: &dyn Fn(usize) -> f64| (0..PRODUCTS).map(f).sum::<f64>() * 0.25;
        ui.horizontal(|ui| {
            chip(ui, "Open products", format!("{open} / {PRODUCTS}"));
            chip(ui, "Forecast", format!("{:.0} MWh", sum(&|p| s.robot.forecast()[p])));
            chip(ui, "Sold (DA + ID)", format!("{:.0} MWh", sum(&|p| mw(pos[p].net_sold()))));
            chip(ui, "Sold day-ahead", format!("{:.0} MWh", sum(&|p| mw(pos[p].da_sold))));
            ui.checkbox(&mut self.reveal_actual, "Reveal actual production");
        });

        let steps = |f: &dyn Fn(usize) -> f64| -> Vec<[f64; 2]> {
            (0..PRODUCTS).flat_map(|p| [[p as f64 / 4.0, f(p)], [(p + 1) as f64 / 4.0, f(p)]]).collect()
        };
        let da = steps(&|p| mw(pos[p].da_sold));
        let fc = steps(&|p| s.robot.forecast()[p]);
        let sold = steps(&|p| mw(pos[p].net_sold()));
        let actual = steps(&|p| s.sc.actual_mw[p]);
        let frontier = (0..PRODUCTS).find(|&p| now < s.sc.gate_closure(p)).map(|p| p as f64 / 4.0);
        let reveal = self.reveal_actual;
        let height = (ui.available_height() - 40.0) * 0.6;

        ui.label(RichText::new("Position by delivery quarter-hour (MW)").strong());
        Plot::new("portfolio")
            .height(height)
            .legend(Legend::default())
            .include_y(0.0)
            .x_axis_label("delivery hour")
            .show(ui, |plot| {
                plot.line(line("sold day-ahead", da).color(GREY).width(1.5));
                plot.line(line("latest forecast (target)", fc).color(BLUE).width(2.0));
                plot.line(line("sold DA + intraday", sold).color(ORANGE).width(2.0));
                if reveal {
                    plot.line(line("actual production", actual).color(GREEN).width(1.5));
                }
                if let Some(x) = frontier {
                    plot.vline(VLine::new("gate frontier (left = closed)", x).color(RED));
                }
            });

        ui.label(RichText::new("Intraday mark-to-market P&L (EUR)").strong());
        let sc_open = s.sc.session_open;
        Plot::new("mtm")
            .height(ui.available_height())
            .x_axis_formatter(move |m: GridMark, _| (sc_open + chrono_minutes(m.value)).format("%H:%M").to_string())
            .show(ui, |plot| {
                plot.line(line("MtM", self.history.mtm.clone()).color(YELLOW).fill(0.0));
            });
    }

    fn product_view(&mut self, ui: &mut Ui) {
        let p = self.product;
        let s = &self.session;
        let now = s.now();
        let gate = s.sc.gate_closure(p);
        let pos = s.robot.positions.products[p];
        let book = s.ex.book(p);
        let working = s.robot.gateway.active(p);

        ui.horizontal_top(|ui| {
            // Order book ladder.
            ui.vertical(|ui| {
                ui.set_width(330.0);
                ui.label(RichText::new(format!("Order book {}", product_label(p))).strong());
                let robot_at = |side: Side, price| {
                    working.filter(|o| o.side == side && o.price == price).map(|o| mw(o.qty - o.filled))
                };
                let bar = |q: f64| "█".repeat(((q * 1.5).round() as usize).clamp(1, 18));
                Grid::new("ladder").num_columns(4).spacing([12.0, 2.0]).show(ui, |ui| {
                    ui.label(RichText::new("bid MW").small());
                    ui.label(RichText::new("price").small());
                    ui.label(RichText::new("ask MW").small());
                    ui.label(RichText::new("robot").small());
                    ui.end_row();
                    for (price, qty) in book.depth(Side::Sell, 5).into_iter().rev() {
                        ui.label("");
                        ui.label(RichText::new(format!("{:>8.2}", eur(price))).monospace().color(RED));
                        ui.label(RichText::new(format!("{:>5.1} {}", mw(qty), bar(mw(qty)))).monospace().color(RED));
                        robot_cell(ui, robot_at(Side::Sell, price), "SELL");
                        ui.end_row();
                    }
                    for (price, qty) in book.depth(Side::Buy, 5) {
                        ui.label(RichText::new(format!("{} {:>5.1}", bar(mw(qty)), mw(qty))).monospace().color(GREEN));
                        ui.label(RichText::new(format!("{:>8.2}", eur(price))).monospace().color(GREEN));
                        ui.label("");
                        robot_cell(ui, robot_at(Side::Buy, price), "BUY");
                        ui.end_row();
                    }
                });
                if book.is_empty() {
                    ui.colored_label(GREY, if now >= gate { "Gate closed: book empty" } else { "Book empty" });
                }
            });
            ui.add_space(32.0);
            // Product facts.
            ui.vertical(|ui| {
                ui.label(RichText::new("Position").strong());
                let forecast = s.robot.forecast()[p];
                let gap = forecast - mw(pos.net_sold());
                Grid::new("facts").num_columns(2).striped(true).show(ui, |ui| {
                    fact(ui, "Delivery", format!("{} – {}", self.clock(delivery_start(p)), product_label(p + 1).replace("24:00", "00:00")));
                    fact(ui, "Gate closure", self.clock(gate));
                    fact(ui, "Status", if now < gate { format!("open, {} min to gate", gate - now) } else { "closed".into() });
                    fact(ui, "Day-ahead", format!("{:.1} MW @ {:.2}", mw(pos.da_sold), pos.da_price));
                    fact(ui, "Forecast (target)", format!("{forecast:.1} MW"));
                    fact(ui, "Sold DA + ID", format!("{:.1} MW", mw(pos.net_sold())));
                    fact(ui, "Gap to hedge", format!("{gap:+.1} MW"));
                    fact(ui, "Intraday", format!("bought {:.1} / sold {:.1} MW", mw(pos.bought), mw(pos.sold)));
                    fact(ui, "Working order", match working {
                        Some(o) => format!("{:?} {:.1} MW @ {:.2}", o.side, mw(o.qty - o.filled), eur(o.price)),
                        None => "none".into(),
                    });
                    if self.reveal_actual {
                        fact(ui, "Actual production", format!("{:.1} MW", s.sc.actual_mw[p]));
                    }
                });
            });
        });
        ui.separator();

        let sc_open = s.sc.session_open;
        let fmt = move |m: GridMark, _: &std::ops::RangeInclusive<f64>| {
            (sc_open + chrono_minutes(m.value)).format("%H:%M").to_string()
        };
        let link = egui::Id::unique("product-x");
        let half = (ui.available_height() - 40.0) / 2.0;
        let fills = &self.history.fills[p];
        let points = |side: Side, f: &dyn Fn(&crate::history::FillMark) -> f64| -> Vec<[f64; 2]> {
            fills.iter().filter(|x| x.side == side).map(|x| [x.t, f(x)]).collect()
        };

        ui.label(RichText::new("Mid price and robot fills (EUR/MWh)").strong());
        Plot::new("price")
            .height(half)
            .legend(Legend::default())
            .link_axis(link, Vec2b::new(true, false))
            .x_axis_formatter(fmt)
            .show(ui, |plot| {
                plot.line(line("mid", self.history.mid[p].clone()).color(BLUE));
                plot.hline(HLine::new("day-ahead price", pos.da_price).color(GREY));
                plot.points(Points::new("robot buys", points(Side::Buy, &|x| x.price)).color(GREEN).shape(MarkerShape::Up).radius(4.0));
                plot.points(Points::new("robot sells", points(Side::Sell, &|x| x.price)).color(RED).shape(MarkerShape::Down).radius(4.0));
                plot.vline(VLine::new("gate closure", gate as f64).color(ORANGE));
            });

        ui.label(RichText::new("Hedge: forecast vs sold position (MW)").strong());
        Plot::new("position")
            .height(ui.available_height())
            .legend(Legend::default())
            .link_axis(link, Vec2b::new(true, false))
            .x_axis_formatter(fmt)
            .show(ui, |plot| {
                plot.line(line("forecast (target)", self.history.forecast[p].clone()).color(BLUE).width(2.0));
                plot.line(line("sold DA + ID", self.history.net_sold[p].clone()).color(ORANGE).width(2.0));
                plot.hline(HLine::new("sold day-ahead", mw(pos.da_sold)).color(GREY));
                plot.vline(VLine::new("gate closure", gate as f64).color(ORANGE));
            });
    }

    fn settlement_view(&mut self, ui: &mut Ui) {
        let Some(r) = self.session.report() else {
            ui.label("Settlement happens after the last gate closure.");
            return;
        };
        ui.horizontal(|ui| {
            chip(ui, "Total P&L", format!("{:.0} €", r.total));
            chip(ui, "Without robot", format!("{:.0} €", r.no_robot_total));
            chip(ui, "Robot value", format!("{:+.0} €", r.total - r.no_robot_total));
            let cut = 100.0 * (1.0 - r.abs_imbalance_mwh / r.abs_imbalance_no_robot_mwh.max(1e-9));
            chip(ui, "Imbalance", format!("{:.1} vs {:.1} MWh ({cut:.0}% less)", r.abs_imbalance_mwh, r.abs_imbalance_no_robot_mwh));
        });

        ui.label(RichText::new("Imbalance per delivery hour (MWh, + long / − short)").strong());
        let bars = |f: &dyn Fn(usize) -> f64, offset: f64| -> Vec<Bar> {
            (0..24).map(|h| Bar::new(h as f64 + offset, f(h)).width(0.38)).collect()
        };
        let with = bars(&|h| r.hours[h].imbalance_mwh, 0.3);
        let without = bars(&|h| r.hours[h].imbalance_no_robot_mwh, 0.7);
        Plot::new("imbalance")
            .height(ui.available_height() * 0.45)
            .legend(Legend::default())
            .x_axis_label("delivery hour")
            .show(ui, |plot| {
                plot.bar_chart(BarChart::new("without robot", without).color(GREY));
                plot.bar_chart(BarChart::new("with robot", with).color(ORANGE));
            });

        ScrollArea::vertical().show(ui, |ui| {
            Grid::new("hours").striped(true).num_columns(7).show(ui, |ui| {
                for h in ["hour", "DA sold", "forecast @gate", "actual", "ID net buy", "imbalance", "no robot"] {
                    ui.label(RichText::new(h).strong());
                }
                ui.end_row();
                for (h, row) in r.hours.iter().enumerate() {
                    ui.monospace(format!("{h:02}:00"));
                    for v in [row.da_sold_mwh, row.final_forecast_mwh, row.actual_mwh, row.intraday_net_bought_mwh, row.imbalance_mwh, row.imbalance_no_robot_mwh] {
                        ui.monospace(format!("{v:>8.1}"));
                    }
                    ui.end_row();
                }
            });
        });
    }

    // ------------------------------------------------------------------ event feed

    fn event_feed(&mut self, ui: &mut Ui) {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Events").strong());
            ui.checkbox(&mut self.show[0], RichText::new("ops").color(RED));
            ui.checkbox(&mut self.show[1], "orders");
            ui.checkbox(&mut self.show[2], RichText::new("fills").color(GREEN));
            ui.checkbox(&mut self.show[3], RichText::new("market").color(BLUE));
            ui.separator();
            ui.label(RichText::new(format!("{} alerts", self.history.alerts.len())).color(if self.history.alerts.is_empty() { GREY } else { ORANGE }));
        });
        ui.columns(2, |cols| {
            ScrollArea::vertical().id_salt("log").stick_to_bottom(true).auto_shrink(false).show(&mut cols[0], |ui| {
                for line in &self.history.log {
                    let (on, color) = match line.kind {
                        Kind::Ops => (self.show[0], RED),
                        Kind::Order => (self.show[1], GREY),
                        Kind::Fill => (self.show[2], GREEN),
                        Kind::Info => (self.show[3], BLUE),
                    };
                    if on {
                        ui.label(RichText::new(&line.text).monospace().size(11.0).color(color));
                    }
                }
            });
            ScrollArea::vertical().id_salt("alerts").stick_to_bottom(true).auto_shrink(false).show(&mut cols[1], |ui| {
                ui.label(RichText::new("Alerts").strong());
                for a in &self.history.alerts {
                    let color = if a.contains("KILL") { RED } else { ORANGE };
                    ui.label(RichText::new(a).monospace().size(11.0).color(color));
                }
            });
        });
    }
}

impl eframe::App for TradingApp {
    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        if ui.input(|i| i.key_pressed(egui::Key::Space)) && !self.session.is_finished() {
            self.playing = !self.playing;
        }
        let dt = ui.input(|i| i.stable_dt) as f64;
        self.advance(dt);

        Panel::top("toolbar").show(ui, |ui| self.toolbar(ui));
        Panel::left("sidebar").resizable(true).default_size(290.0).show(ui, |ui| self.sidebar(ui));
        Panel::bottom("events").resizable(true).default_size(190.0).show(ui, |ui| self.event_feed(ui));
        CentralPanel::default_margins().show(ui, |ui| self.main_view(ui));

        if self.playing || self.fast_forward {
            ui.ctx().request_repaint();
        }
    }
}

// ---------------------------------------------------------------------- small widgets

/// A plain line: no aggregation of dense points into bands.
fn line<'a>(name: &str, points: Vec<[f64; 2]>) -> Line<'a> {
    Line::new(name, points).allow_band(false)
}

fn chrono_minutes(m: f64) -> chrono::TimeDelta {
    chrono::TimeDelta::minutes(m.round() as i64)
}

fn money_row(ui: &mut Ui, label: &str, v: f64) {
    ui.label(label);
    let color = if v >= 0.0 { GREEN } else { RED };
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.label(RichText::new(format!("{v:>10.0} €")).monospace().color(color));
    });
    ui.end_row();
}

fn count_row(ui: &mut Ui, label: &str, n: usize, color: Option<Color32>) {
    ui.label(label);
    let text = RichText::new(n.to_string()).monospace();
    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.label(match color {
            Some(c) if n > 0 => text.color(c),
            _ => text,
        });
    });
    ui.end_row();
}

fn fact(ui: &mut Ui, label: &str, value: String) {
    ui.label(RichText::new(label).color(GREY));
    ui.label(RichText::new(value).monospace());
    ui.end_row();
}

fn chip(ui: &mut Ui, label: &str, value: String) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.vertical(|ui| {
            ui.label(RichText::new(label).small().color(GREY));
            ui.label(RichText::new(value).strong().size(16.0));
        });
    });
}

fn robot_cell(ui: &mut Ui, qty: Option<f64>, side: &str) {
    match qty {
        Some(q) => ui.label(RichText::new(format!("◀ {side} {q:.1}")).strong().color(YELLOW)),
        None => ui.label(""),
    };
}
