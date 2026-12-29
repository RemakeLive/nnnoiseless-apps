use crate::{
    audio::{self, Feedback, Node, Stop, MAX_GAIN_DB},
    dsp::MODELS,
    graph,
    lang::{self, tr},
};
use anyhow::Result;
use fltk::{
    app,
    button::{Button, CheckButton, ToggleButton},
    draw,
    enums::{Align, CallbackTrigger, Color, Font, FrameType},
    frame::Frame,
    group::{Group, Tabs},
    input::Input,
    menu::Choice,
    misc::Progress,
    prelude::*,
    valuator::HorNiceSlider,
    window::Window,
};
use std::{
    path::PathBuf,
    sync::{atomic::Ordering, Arc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    Icon, TrayIconBuilder,
};

fn icon(active: bool) -> Result<Icon> {
    let mut rgba = Vec::new();
    for y in 0i32..32 {
        for x in 0i32..32 {
            let dx = (x - 16).abs();
            let dy = y - 16;
            let inside = dx * dx + dy * dy <= 240;
            let bar = dx <= 1
                || (4..=6).contains(&dx) && dy.abs() <= 6
                || (9..=10).contains(&dx) && dy.abs() <= 3;
            let body = if active {
                [40, 150, 80, 255]
            } else {
                [110, 110, 110, 255]
            };
            rgba.extend(if !inside {
                [0, 0, 0, 0]
            } else if bar && dy.abs() <= 10 {
                [255, 255, 255, 255]
            } else {
                body
            });
        }
    }
    Ok(Icon::from_rgba(rgba, 32, 32)?)
}

fn config_path() -> Option<PathBuf> {
    #[cfg(windows)]
    let base = PathBuf::from(std::env::var_os("APPDATA")?);
    #[cfg(not(windows))]
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("denoise-tray.conf"))
}

const DEFAULT_MONITOR: &str = "@default";
const ACTIVE: Color = Color::from_rgb(22, 157, 115);
const IDLE: Color = Color::from_rgb(128, 128, 128);

#[derive(Default)]
struct Slot {
    enabled: bool,
    sink: bool,
    name: String,
    monitor: String,
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Theme {
    #[default]
    Light,
    Dark,
    System,
    Ocean,
    Forest,
    Solarized,
}

impl Theme {
    fn apply(self, defaults: [(u8, u8, u8); 3]) {
        app::set_scheme(app::Scheme::Gtk);
        // background2 can adjust the foreground for contrast.
        let [(r, g, b), (r2, g2, b2), (fr, fg, fb)] = match self {
            Self::Dark => [(43, 43, 43), (60, 60, 60), (240, 240, 240)],
            Self::Ocean => [(20, 35, 50), (34, 56, 78), (225, 238, 248)],
            Self::Forest => [(24, 38, 28), (38, 58, 42), (232, 244, 232)],
            Self::Solarized => [(253, 246, 227), (238, 232, 213), (80, 90, 100)],
            Self::Light => [(243, 246, 248), (255, 255, 255), (28, 42, 54)],
            Self::System => defaults,
        };
        app::background(r, g, b);
        app::background2(r2, g2, b2);
        app::foreground(fr, fg, fb);
    }
}

struct Config {
    input: String,
    model: String,
    gain_db: f32,
    english: bool,
    theme: Theme,
    show_all_devices: bool,
    aec: bool,
    aec_ref: String,
    slots: [Slot; 6],
}
impl Default for Config {
    fn default() -> Self {
        Self {
            input: String::new(),
            model: String::new(),
            gain_db: 0.,
            english: true,
            theme: Theme::default(),
            show_all_devices: false,
            aec: false,
            aec_ref: String::new(),
            slots: Default::default(),
        }
    }
}
impl Config {
    fn load() -> Self {
        config_path().map_or_else(Self::default, |path| {
            Self::from_file(std::fs::read_to_string(path))
        })
    }

    fn from_file(contents: std::io::Result<String>) -> Self {
        let mut this = Self::default();
        let text = match contents {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                this.slots[0].enabled = true;
                this.slots[0].name = tr("title").to_owned();
                return this;
            }
            Err(_) => return this,
        };
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            match key {
                "input" => this.input = value.to_string(),
                "model" => this.model = value.to_string(),
                "gain_db" => {
                    this.gain_db = value
                        .parse::<f32>()
                        .ok()
                        .filter(|v| v.is_finite())
                        .unwrap_or_default()
                        .clamp(-MAX_GAIN_DB, MAX_GAIN_DB)
                }
                "language" => this.english = value != "es",
                "show_all_devices" => this.show_all_devices = value == "1",
                "aec" => this.aec = value == "1",
                "aec_ref" => this.aec_ref = value.to_string(),
                "theme" => {
                    this.theme = match value {
                        "dark" => Theme::Dark,
                        "system" => Theme::System,
                        "ocean" => Theme::Ocean,
                        "forest" => Theme::Forest,
                        "solarized" => Theme::Solarized,
                        _ => Theme::Light,
                    }
                }
                _ => {
                    let Some((number, field)) =
                        key.strip_prefix("dev").and_then(|s| s.split_once('.'))
                    else {
                        continue;
                    };
                    let Ok(n @ 1..=6) = number.parse::<usize>() else {
                        continue;
                    };
                    let slot = &mut this.slots[n - 1];
                    match field {
                        "enabled" => slot.enabled = value == "1",
                        "kind" => slot.sink = value == "sink",
                        "name" => slot.name = value.to_string(),
                        "monitor" => slot.monitor = value.to_string(),
                        _ => (),
                    }
                }
            }
        }
        this
    }
    fn serialize(&self) -> String {
        let mut text = format!(
            "input={}\nmodel={}\ngain_db={}\nlanguage={}\ntheme={}\nshow_all_devices={}\naec={}\naec_ref={}\n",
            self.input,
            self.model,
            self.gain_db,
            if self.english { "en" } else { "es" },
            match self.theme {
                Theme::Light => "light",
                Theme::Dark => "dark",
                Theme::System => "system",
                Theme::Ocean => "ocean",
                Theme::Forest => "forest",
                Theme::Solarized => "solarized",
            },
            self.show_all_devices as u8,
            self.aec as u8,
            self.aec_ref,
        );
        for (i, slot) in self.slots.iter().enumerate() {
            let n = i + 1;
            text.push_str(&format!(
                "dev{n}.enabled={}\ndev{n}.kind={}\ndev{n}.name={}\ndev{n}.monitor={}\n",
                slot.enabled as u8,
                if slot.sink { "sink" } else { "mic" },
                slot.name,
                slot.monitor
            ));
        }
        text
    }
    fn save(&self) {
        let Some(path) = config_path() else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(path, self.serialize());
    }
    fn has_mic(&self) -> bool {
        self.slots.iter().any(|s| s.enabled && !s.sink)
    }
    fn devices(&self) -> Vec<audio::VirtualDevice> {
        let mut devices = Vec::new();
        for (i, slot) in self.slots.iter().enumerate() {
            if !slot.enabled {
                continue;
            }
            let name = if slot.name.trim().is_empty() {
                format!("{} {}", tr(if slot.sink { "sink" } else { "mic" }), i + 1)
            } else {
                slot.name.clone()
            };
            let kind = if slot.sink {
                let monitor = match slot.monitor.as_str() {
                    "" => audio::MonitorTarget::Off,
                    DEFAULT_MONITOR => audio::MonitorTarget::SystemDefault,
                    name => audio::MonitorTarget::Device(name.to_owned()),
                };
                audio::Kind::Sink(monitor)
            } else {
                audio::Kind::Mic
            };
            devices.push(audio::VirtualDevice {
                slot: i + 1,
                name,
                kind,
            });
        }
        devices
    }
}

#[derive(Default)]
struct DeviceList {
    labels: Vec<String>,
    keys: Vec<String>,
}

fn reference_list(outputs: &DeviceList, saved: &str) -> DeviceList {
    let mut list = DeviceList::default();
    for (label, key) in outputs.labels.iter().zip(&outputs.keys) {
        if key != DEFAULT_MONITOR {
            list.labels.push(label.clone());
            list.keys.push(key.clone());
        }
    }
    if !saved.is_empty() && saved != DEFAULT_MONITOR && !list.keys.iter().any(|k| k == saved) {
        list.labels.push(format!("[{}] {saved}", tr("unavailable")));
        list.keys.push(saved.to_owned());
    }
    list
}

fn device_list(nodes: &[Node], input: bool, config: &Config) -> DeviceList {
    let mut list = DeviceList::default();
    if !input {
        list.labels.push(DEFAULT_MONITOR.into());
        list.keys.push(DEFAULT_MONITOR.into());
    }
    let sanitize = |label: &str| label.replace(['/', '|', '&', '\t', '@', '\\', '\r', '\n'], " ");
    let mut seen = std::collections::HashMap::new();
    for node in nodes.iter().filter(|n| n.input == input) {
        let selected = if input {
            config.input == node.name
        } else {
            config.slots.iter().any(|s| s.monitor == node.name)
        };
        if node.virtual_node && !config.show_all_devices && !selected {
            continue;
        }
        // Sink monitors are playback copies. Hide them from the microphone
        // list unless the user asked to see every device or already saved one.
        if input && node.monitor && !config.show_all_devices && !selected {
            continue;
        }
        let mut label = sanitize(&node.label);
        if input && node.monitor {
            label = format!("{} {label}", tr("monitor_source"));
        }
        let count = seen.entry(label.clone()).or_insert(0);
        *count += 1;
        if *count > 1 {
            label.push_str(&format!(" ({count})"));
        }
        list.labels.push(label);
        list.keys.push(node.name.clone());
    }
    // Keep missing explicit targets visible. Silently picking a different
    // microphone on restart could capture the wrong audio.
    let mut preserve = |key: &String| {
        if !key.is_empty() && !list.keys.contains(key) {
            list.labels
                .push(format!("[{}] {}", tr("unavailable"), sanitize(key)));
            list.keys.push(key.clone());
        }
    };
    if input {
        preserve(&config.input);
    } else {
        for slot in &config.slots {
            preserve(&slot.monitor);
        }
    }
    list
}

fn selector(
    x: i32,
    y: i32,
    w: i32,
    label: &'static str,
    first: &str,
    list: &DeviceList,
    saved: &str,
) -> Choice {
    let mut choice = Choice::new(x, y, w, 30, label);
    populate(&mut choice, first, list, saved);
    choice
}

#[cfg(windows)]
fn open_cable_setup() {
    let _ = std::process::Command::new("explorer")
        .arg(crate::cables::VB_CABLE_URL)
        .spawn();
}

#[cfg(windows)]
fn show_cable_rows(rows: &mut [Row; 6], status: &graph::CableStatus) {
    rows[0]
        .name
        .set_value(status.outgoing.as_deref().unwrap_or(tr("unavailable")));
    rows[1]
        .name
        .set_value(status.incoming.as_deref().unwrap_or(tr("unavailable")));
}

fn populate(choice: &mut Choice, first: &str, list: &DeviceList, saved: &str) {
    choice.clear();
    choice.add_choice(first);
    for name in &list.labels {
        // Physical display names have @ stripped, so only the sentinel translates.
        if name == DEFAULT_MONITOR {
            choice.add_choice(tr("default"));
        } else {
            choice.add_choice(&format!(" {name}"));
        }
    }
    choice.set_value(selection_index(&list.keys, saved));
}

fn selection_index(names: &[String], saved: &str) -> i32 {
    names
        .iter()
        .position(|n| n == saved)
        .map_or(0, |i| i as i32 + 1)
}

fn selected(index: i32, names: &[String]) -> String {
    names.get((index - 1) as usize).cloned().unwrap_or_default()
}

fn slot_switch(y: i32, enabled: bool) -> ToggleButton {
    let mut switch = ToggleButton::new(42, y + 5, 38, 20, "");
    switch.set_frame(FrameType::FlatBox);
    switch.set_value(enabled);
    switch.draw(|button| {
        let (x, y) = (button.x(), button.y());
        draw::set_draw_color(if button.value() { ACTIVE } else { IDLE });
        draw::draw_rounded_rectf(x, y, 38, 20, 10);
        draw::set_draw_color(Color::White);
        draw::draw_pie(
            x + if button.value() { 21 } else { 3 },
            y + 3,
            14,
            14,
            0.,
            360.,
        );
    });
    switch
}

struct Row {
    activity: Frame,
    enabled: ToggleButton,
    name: Input,
    kind: Choice,
    monitor: Choice,
}
impl Row {
    fn slot(&mut self, names: &[String]) -> Slot {
        let sink = self.kind.value() == 1;
        if sink != self.monitor.active() {
            if sink {
                self.monitor.activate();
            } else {
                self.monitor.deactivate();
            }
            // FLTK does not repaint the enable state change on its own.
            self.monitor.redraw();
        }
        Slot {
            enabled: self.enabled.value(),
            name: self.name.value().replace(['\r', '\n'], " "),
            sink,
            monitor: selected(self.monitor.value(), names),
        }
    }
}

struct Worker {
    // Device edits take effect at the next start. Never attribute activity
    // from a running mic or monitor to a newly selected output.
    monitors: [Option<String>; 6],
    stop: Stop,
    thread: Option<JoinHandle<Result<()>>>,
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        match self.thread.take().unwrap().join() {
            Ok(_) => (),
            Err(_) => eprintln!("{}", tr("panic")),
        }
    }
}

const FLOOR_DB: f32 = -60.;

fn peak_db(peak: f32) -> f32 {
    (20. * peak.log10()).clamp(FLOOR_DB, 0.)
}

fn peak_label(db: f32, level: f32) -> String {
    if db > FLOOR_DB {
        format!("{db:.1} dBFS")
    } else if level > 0. {
        "≤ −60 dBFS".into()
    } else {
        "−∞ dBFS".into()
    }
}

fn caption(x: i32, y: i32, w: i32, label: &'static str) -> Frame {
    let mut text = Frame::new(x, y, w, 24, label);
    text.set_align(Align::Inside | Align::Left);
    text.set_label_font(Font::HelveticaBold);
    text
}

fn scale(y: i32, marks: &[&str]) {
    for (i, label) in marks.iter().enumerate() {
        let center = 54 + 612 * i as i32 / (marks.len() as i32 - 1);
        let mut text = Frame::new(center - 22, y, 44, 18, "");
        text.set_label(label);
        text.set_label_size(12);
    }
}

fn peak_meter() -> Progress {
    let mut meter = Progress::new(46, 324, 628, 14, "");
    meter.set_minimum(FLOOR_DB.into());
    meter.set_maximum(0.);
    meter.set_value(FLOOR_DB.into());
    meter.super_draw(false);
    meter.draw(|m| {
        draw::set_draw_color(Color::Background);
        draw::draw_rectf(m.x(), m.y(), m.w(), m.h());
        // One segment per dB, with the last 6 dB highlighted.
        let active = (m.value() - m.minimum()).round() as i32;
        let idle = Color::color_average(Color::Foreground, Color::Background, 0.16);
        for i in 0..60 {
            let left = i * m.w() / 60;
            let right = (i + 1) * m.w() / 60;
            draw::set_draw_color(if i >= active {
                idle
            } else if i >= 54 {
                Color::from_rgb(222, 143, 24)
            } else {
                ACTIVE
            });
            draw::draw_rectf(m.x() + left, m.y(), right - left - 2, m.h());
        }
    });
    meter
}

pub fn run() -> Result<()> {
    let mut config = Config::load();
    lang::set_english(config.english);
    let _app = app::App::default();
    let defaults = [Color::Background, Color::Background2, Color::Foreground].map(|c| c.to_rgb());
    #[cfg(windows)]
    for (index, slot) in config.slots.iter_mut().enumerate() {
        slot.enabled &= index < 2;
        slot.sink = index == 1;
        if index >= 2 {
            slot.name.clear();
        }
    }
    let mut nodes = Vec::new();
    let mut inputs = device_list(&nodes, true, &config);
    let mut outputs = device_list(&nodes, false, &config);
    let mut references = reference_list(&outputs, &config.aec_ref);
    let mut window = Window::new(200, 200, 720, 456, tr("title"));
    #[cfg(windows)]
    let mut tabs = Tabs::new(12, 12, 696, 432, "");
    #[cfg(not(windows))]
    let tabs = Tabs::new(12, 12, 696, 432, "");
    let mut general = Group::new(12, 44, 696, 400, tr("general"));
    let (changed, edits) = app::channel::<()>();
    config.theme.apply(defaults);
    let mut heading = caption(44, 73, 430, tr("suppression"));
    heading.set_label_size(21);
    let mut toggle = ToggleButton::new(514, 64, 162, 40, tr("start"));
    toggle.set_frame(FrameType::RFlatBox);
    toggle.set_color(Color::from_rgb(30, 79, 105));
    toggle.set_selection_color(Color::from_rgb(13, 118, 87));
    toggle.set_label_color(Color::White);
    toggle.set_label_font(Font::HelveticaBold);
    let mut input_label = caption(44, 115, 410, tr("mic"));
    let mut input = selector(44, 141, 410, "", tr("default"), &inputs, &config.input);
    config.input = selected(input.value(), &inputs.keys);
    let mut model_label = caption(476, 115, 200, tr("model"));
    let mut model = selector(
        476,
        141,
        200,
        "",
        &MODELS.join("|"),
        &DeviceList::default(),
        "",
    );
    if let Some(i) = MODELS.iter().position(|&m| m == config.model) {
        model.set_value(i as i32);
    }
    input.emit(changed, ());
    model.emit(changed, ());
    let mut aec_toggle = CheckButton::new(44, 180, 250, 28, tr("aec"));
    aec_toggle.set_value(config.aec);
    aec_toggle.emit(changed, ());
    let mut aec_ref_label = caption(310, 180, 150, tr("aec_ref"));
    let mut aec_ref = selector(
        460,
        178,
        216,
        "",
        tr("default"),
        &references,
        &config.aec_ref,
    );
    if !config.aec {
        aec_ref.deactivate();
    }
    aec_ref.emit(changed, ());
    let mut gain_label = caption(44, 235, 178, tr("gain"));
    let mut gain_value = caption(224, 235, 110, "");
    gain_value.set_label(&format!("{:+.1} dB", config.gain_db));
    let mut gain = HorNiceSlider::new(44, 266, 632, 24, "");
    gain.set_bounds(-f64::from(MAX_GAIN_DB), MAX_GAIN_DB.into());
    gain.set_step(1., 10);
    gain.set_value(config.gain_db.into());
    gain.set_selection_color(ACTIVE);
    gain.set_tooltip(tr("gain_hint"));
    gain.set_trigger(CallbackTrigger::Changed);
    gain.emit(changed, ());
    let mut reset = Button::new(550, 232, 126, 30, tr("reset_gain"));
    let mut slider = gain.clone();
    reset.set_callback(move |_| {
        slider.set_value(0.);
        changed.send(());
    });
    scale(291, &["−6", "−3", "0", "+3", "+6"]);
    let mut peak_caption = caption(44, 332, 180, tr("peak"));
    let mut limiting = caption(244, 332, 300, tr("limiting"));
    limiting.set_align(Align::Inside | Align::Right);
    limiting.hide();
    let mut peak_value = caption(546, 332, 130, "−∞ dBFS");
    peak_value.set_align(Align::Inside | Align::Right);
    let mut meter = peak_meter();
    meter.resize(meter.x(), 364, meter.w(), meter.h());
    scale(382, &["−60", "−48", "−36", "−24", "−12", "0"]);
    general.end();

    let mut devices = Group::new(12, 44, 696, 400, tr("devices"));
    let mut enabled_label = caption(24, 54, 76, tr("enabled"));
    let mut name_label = caption(100, 54, 204, tr("name"));
    let mut kind_label = caption(314, 54, 138, tr("kind"));
    let mut monitor_label = caption(462, 54, 230, tr("monitor"));
    let mut rows: [Row; 6] = std::array::from_fn(|i| {
        let slot = &config.slots[i];
        let y = 84 + 40 * i as i32;
        let mut activity = Frame::new(24, y + 9, 12, 12, "");
        activity.set_frame(FrameType::FlatBox);
        activity.set_color(IDLE);
        let mut enabled = slot_switch(y, slot.enabled);
        let mut name = Input::new(100, y, 204, 30, "");
        name.set_value(&slot.name);
        let mut kind = Choice::new(314, y, 138, 30, "");
        kind.add_choice(tr("mic"));
        kind.add_choice(tr("sink"));
        kind.set_value(slot.sink as i32);
        let mut monitor = selector(462, y, 230, "", tr("off"), &outputs, &slot.monitor);
        if !slot.sink {
            monitor.deactivate();
        }
        #[cfg(windows)]
        {
            name.set_readonly(true);
            name.set_text_size(13);
            kind.deactivate();
            if i >= 2 {
                activity.hide();
                enabled.hide();
                name.hide();
                kind.hide();
                monitor.hide();
            }
        }
        enabled.emit(changed, ());
        name.set_trigger(CallbackTrigger::Changed);
        name.emit(changed, ());
        kind.emit(changed, ());
        monitor.emit(changed, ());
        Row {
            activity,
            enabled,
            name,
            kind,
            monitor,
        }
    });
    #[cfg(windows)]
    let mut apply_label = Frame::new(24, 348, 668, 28, tr("apply"));
    #[cfg(not(windows))]
    let mut apply_label = Frame::new(24, 332, 490, 30, tr("apply"));
    apply_label.set_align(Align::Inside | Align::Left);
    #[cfg(windows)]
    let mut refresh = Button::new(520, 384, 172, 30, tr("refresh"));
    #[cfg(not(windows))]
    let mut refresh = Button::new(520, 332, 172, 30, tr("refresh"));
    #[cfg(windows)]
    let mut setup = Button::new(24, 384, 280, 30, tr("setup_cable"));
    #[cfg(windows)]
    setup.set_callback(|_| open_cable_setup());
    // Registry synchronization can take seconds on a stalled server. Keep
    // editing and audio controls available while discovery runs.
    let (found, scans) = std::sync::mpsc::channel();
    refresh.set_callback(move |button| {
        button.deactivate();
        let found = found.clone();
        thread::spawn(move || {
            #[cfg(windows)]
            let result = graph::enumerate().map(|nodes| (nodes, graph::cable_status().ok()));
            #[cfg(not(windows))]
            let result = graph::enumerate();
            let _ = found.send(result);
        });
    });
    refresh.do_callback();
    devices.end();

    let mut settings = Group::new(12, 44, 696, 400, tr("settings"));
    let mut language = selector(
        220,
        112,
        340,
        tr("language"),
        tr("languages"),
        &DeviceList::default(),
        "",
    );
    language.set_value(config.english as i32);
    language.emit(changed, ());
    let mut theme = selector(
        220,
        164,
        340,
        tr("theme"),
        tr("themes"),
        &DeviceList::default(),
        "",
    );
    theme.set_value(config.theme as i32);
    theme.emit(changed, ());
    let mut show_all = CheckButton::new(220, 216, 340, 30, tr("show_all_devices"));
    show_all.set_value(config.show_all_devices);
    #[cfg(windows)]
    show_all.hide();
    show_all.emit(changed, ());
    settings.end();
    tabs.end();
    window.end();
    window.size_range(720, 456, 720, 456);

    let show = MenuItem::new(tr("show"), true, None);
    let power = MenuItem::new(tr("power"), true, None);
    let quit = MenuItem::new(tr("quit"), true, None);
    let menu = Menu::new();
    menu.append(&show)?;
    menu.append(&power)?;
    menu.append(&quit)?;
    let tray = TrayIconBuilder::new()
        .with_tooltip(tr("title"))
        .with_icon(icon(false)?)
        .with_menu(Box::new(menu))
        .build();
    if let Err(e) = &tray {
        eprintln!("{}: {e}", tr("tray"));
    }
    window.set_callback(|w| w.hide());
    if !config.has_mic() {
        input.deactivate();
    }
    window.show();
    let mut worker: Option<Worker> = None;
    let mut feedback: Option<Arc<Feedback>> = None;
    let mut previous = (String::new(), 0, false, String::new());
    let mut display_db = FLOOR_DB;
    let mut below_floor = false;
    let mut limited_until = Instant::now();
    let mut overload_until = Instant::now();
    let mut save_at = None;
    #[cfg(windows)]
    let mut cable_ready = false;
    #[cfg(windows)]
    let mut cable_prompted = false;
    #[cfg(windows)]
    let mut start_requested = std::env::args().nth(1).as_deref() == Some("--start");
    #[cfg(windows)]
    let mut last_cables = graph::CableStatus::default();
    let poll = Duration::from_millis(50);
    let mut next_poll = Instant::now() + poll;
    loop {
        if let Err(e) = app::wait_for(
            next_poll
                .saturating_duration_since(Instant::now())
                .as_secs_f64(),
        ) {
            if save_at.is_some() {
                config.save();
            }
            return Err(e.into());
        }
        let mut rebuild = false;
        if let Ok(result) = scans.try_recv() {
            refresh.activate();
            match result {
                #[cfg(windows)]
                Ok((updated, status)) => {
                    nodes = updated;
                    if let Some(status) = status {
                        last_cables = status;
                        show_cable_rows(&mut rows, &last_cables);
                        cable_ready = last_cables.outgoing.is_some();
                        apply_label.set_label(tr(if cable_ready { "apply" } else { "no_cable" }));
                        if start_requested && cable_ready && config.has_mic() {
                            toggle.set_value(true);
                            start_requested = false;
                        }
                        if !cable_ready && !cable_prompted {
                            cable_prompted = true;
                            let _ = tabs.set_value(&devices);
                            if fltk::dialog::choice2_default(
                                tr("no_cable"),
                                tr("setup_later"),
                                tr("setup_cable"),
                                "",
                            ) == Some(1)
                            {
                                open_cable_setup();
                            }
                        }
                    }
                    rebuild = true;
                }
                #[cfg(not(windows))]
                Ok(updated) => {
                    nodes = updated;
                    rebuild = true;
                }
                Err(e) => fltk::dialog::alert_default(&format!("{}: {e:#}", tr("audio"))),
            }
        }
        if edits.recv().is_some() {
            // Coalesce drag events. The widgets already hold their latest values.
            while edits.recv().is_some() {}
            config.input = selected(input.value(), &inputs.keys);
            config.model = MODELS[model.value() as usize].to_string();
            config.aec = aec_toggle.value();
            config.aec_ref = selected(aec_ref.value(), &references.keys);
            if config.aec != aec_ref.active() {
                if config.aec {
                    aec_ref.activate();
                } else {
                    aec_ref.deactivate();
                }
                aec_ref.redraw();
            }
            if config.gain_db != gain.value() as f32 {
                config.gain_db = gain.value() as f32;
                gain_value.set_label(&format!("{:+.1} dB", config.gain_db));
                if let Some(fb) = &feedback {
                    fb.set_gain(config.gain_db);
                }
            }
            let old_theme = config.theme;
            let old_language = config.english;
            config.english = language.value() == 1;
            config.theme = match theme.value() {
                1 => Theme::Dark,
                2 => Theme::System,
                3 => Theme::Ocean,
                4 => Theme::Forest,
                5 => Theme::Solarized,
                _ => Theme::Light,
            };
            config.slots = std::array::from_fn(|i| rows[i].slot(&outputs.keys));
            let relabel = old_language != config.english;
            if relabel {
                lang::set_english(config.english);
                window.set_label(tr("title"));
                general.set_label(tr("general"));
                devices.set_label(tr("devices"));
                settings.set_label(tr("settings"));
                heading.set_label(tr("suppression"));
                input_label.set_label(tr("mic"));
                model_label.set_label(tr("model"));
                gain_label.set_label(tr("gain"));
                gain.set_tooltip(tr("gain_hint"));
                peak_caption.set_label(tr("peak"));
                limiting.set_label(tr("limiting"));
                reset.set_label(tr("reset_gain"));
                toggle.set_label(tr(if toggle.value() { "stop" } else { "start" }));
                enabled_label.set_label(tr("enabled"));
                name_label.set_label(tr("name"));
                kind_label.set_label(tr("kind"));
                monitor_label.set_label(tr("monitor"));
                apply_label.set_label(tr("apply"));
                refresh.set_label(tr("refresh"));
                #[cfg(windows)]
                {
                    setup.set_label(tr("setup_cable"));
                    show_cable_rows(&mut rows, &last_cables);
                    if !cable_ready {
                        apply_label.set_label(tr("no_cable"));
                    }
                }
                language.set_label(tr("language"));
                theme.set_label(tr("theme"));
                show_all.set_label(tr("show_all_devices"));
                aec_toggle.set_label(tr("aec"));
                aec_ref_label.set_label(tr("aec_ref"));
                theme.clear();
                theme.add_choice(tr("themes"));
                theme.set_value(config.theme as i32);
                for (row, slot) in rows.iter_mut().zip(&config.slots) {
                    row.kind.clear();
                    row.kind.add_choice(tr("mic"));
                    row.kind.add_choice(tr("sink"));
                    row.kind.set_value(slot.sink as i32);
                }
                show.set_text(tr("show"));
                power.set_text(tr("power"));
                quit.set_text(tr("quit"));
                if let Ok(tray) = &tray {
                    let _ = tray.set_tooltip(Some(tr("title")));
                }
            }
            rebuild |= relabel || show_all.value() != config.show_all_devices;
            config.show_all_devices = show_all.value();
            if old_theme != config.theme {
                config.theme.apply(defaults);
                window.redraw();
            }
            save_at = Some(Instant::now() + Duration::from_millis(250));
        }
        if rebuild {
            inputs = device_list(&nodes, true, &config);
            outputs = device_list(&nodes, false, &config);
            references = reference_list(&outputs, &config.aec_ref);
            populate(&mut input, tr("default"), &inputs, &config.input);
            populate(&mut aec_ref, tr("default"), &references, &config.aec_ref);
            for (row, slot) in rows.iter_mut().zip(&config.slots) {
                populate(&mut row.monitor, tr("off"), &outputs, &slot.monitor);
            }
            window.redraw();
        }
        if save_at.is_some_and(|deadline| Instant::now() >= deadline) {
            config.save();
            save_at = None;
        }
        let has_mic = config.has_mic();
        if has_mic != input.active() {
            if has_mic {
                input.activate();
            } else {
                input.deactivate();
            }
        }
        if !window.shown() && tray.is_err() {
            break;
        }
        if let Ok(event) = MenuEvent::receiver().try_recv() {
            if event.id == *quit.id() {
                break;
            }
            if event.id == *show.id() {
                window.show();
            }
            if event.id == *power.id() {
                toggle.set_value(!toggle.value());
            }
        }
        if worker
            .as_ref()
            .is_some_and(|w| w.thread.as_ref().unwrap().is_finished())
        {
            toggle.set_value(false);
        }
        let warning = feedback.as_ref().and_then(|f| f.take_error());
        if worker.is_some()
            && (!toggle.value()
                || previous.0 != config.input
                || previous.1 != model.value()
                || previous.2 != config.aec
                || previous.3 != config.aec_ref)
        {
            drop(worker.take());
            feedback = None;
            limited_until = Instant::now();
            overload_until = Instant::now();
            display_db = FLOOR_DB;
            next_poll = Instant::now();
            toggle.set_label(tr("start"));
            if let Ok(tray) = &tray {
                let _ = tray.set_icon(Some(icon(false)?));
            }
        }
        // Capture can fail while the output pipelines continue running.
        if let Some(message) = warning {
            fltk::dialog::alert(
                window.x() + window.w() / 2,
                window.y() + window.h() / 2,
                &message,
            );
        }
        if toggle.value() && worker.is_none() {
            let m = model.value();
            let source = (!config.input.is_empty()).then(|| config.input.clone());
            let devices = config.devices();
            let model_name = MODELS[m as usize];
            let echo = graph::EchoSettings {
                enabled: config.aec,
                sink: (!config.aec_ref.is_empty() && config.aec_ref != DEFAULT_MONITOR)
                    .then(|| config.aec_ref.clone()),
            };
            let stop = Stop::default();
            let flag = stop.clone();
            let fb = Arc::new(Feedback::default());
            fb.set_gain(config.gain_db);
            let fb_thread = fb.clone();
            let thread = thread::spawn(move || {
                let result =
                    graph::live(source, devices, model_name, echo, flag, fb_thread.clone());
                if let Err(e) = &result {
                    eprintln!("denoise-tray: {e:#}");
                    fb_thread.report_error(format!("{}: {e:#}", tr("audio")));
                }
                result
            });
            worker = Some(Worker {
                monitors: config
                    .slots
                    .each_ref()
                    .map(|s| s.sink.then(|| s.monitor.clone())),
                stop,
                thread: Some(thread),
            });
            feedback = Some(fb);
            previous = (config.input.clone(), m, config.aec, config.aec_ref.clone());
            toggle.set_label(tr("stop"));
            if let Ok(tray) = &tray {
                let _ = tray.set_icon(Some(icon(true)?));
            }
        }
        // FLTK can wake early for redraws. Update the indicators once per interval.
        if Instant::now() >= next_poll {
            next_poll = Instant::now() + poll;
            let level = feedback.as_ref().map_or(0., |f| f.take_level());
            // Immediate attack and 24 dB/s decay at the 50 ms poll interval.
            display_db = peak_db(level).max(display_db - 1.2);
            let quiet = display_db <= FLOOR_DB && level > 0.;
            if meter.value() != f64::from(display_db) || quiet != below_floor {
                below_floor = quiet;
                meter.set_value(display_db.into());
                peak_value.set_label(&peak_label(display_db, level));
            }
            if feedback.as_ref().is_some_and(|f| f.take_limited()) {
                limited_until = Instant::now() + Duration::from_millis(750);
            }
            if feedback
                .as_ref()
                .is_some_and(|f| f.overloaded.swap(false, Ordering::Relaxed))
            {
                overload_until = Instant::now() + Duration::from_secs(2);
            }
            let now = Instant::now();
            if now < overload_until || now < limited_until {
                let status = tr(if now < overload_until {
                    "overload"
                } else {
                    "limiting"
                });
                if limiting.label() != status {
                    limiting.set_label(status);
                }
                limiting.show();
            } else {
                limiting.hide();
            }
            for (i, row) in rows.iter_mut().enumerate() {
                let slot = &config.slots[i];
                let monitor = slot.sink.then_some(slot.monitor.as_str());
                let active = slot.enabled
                    && worker
                        .as_ref()
                        .is_some_and(|w| w.monitors[i].as_deref() == monitor)
                    && feedback.as_ref().is_some_and(|f| f.active(i));
                let color = if active {
                    Color::from_rgb(60, 180, 90)
                } else {
                    IDLE
                };
                if row.activity.color() != color {
                    row.activity.set_color(color);
                    row.activity.redraw();
                }
            }
        }
    }
    if save_at.is_some() {
        config.save();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meter_uses_full_scale_and_shows_gain_changes() {
        assert_eq!(peak_db(0.), FLOOR_DB);
        assert_eq!(peak_label(peak_db(0.), 0.), "−∞ dBFS");
        assert_eq!(peak_label(peak_db(0.0004), 0.0004), "≤ −60 dBFS");
        assert_eq!(peak_db(1.), 0.);
        assert_eq!(peak_db(2.), 0.);
        for gain in [-6., 0., 6.] {
            let peak = 0.1 * 10f32.powf(gain / 20.);
            assert!((peak_db(peak) - (-20. + gain)).abs() < 1e-5);
        }
    }

    #[test]
    fn aec_settings_round_trip_and_default_off() {
        let load = |text: &str| Config::from_file(Ok(text.to_owned()));
        assert!(!load("model=i10").aec);
        assert!(load("model=i10").aec_ref.is_empty());
        let config = load("aec=1\naec_ref=alsa_output.pci");
        assert!(config.aec);
        assert_eq!(config.aec_ref, "alsa_output.pci");
        let saved = load(&config.serialize());
        assert!(saved.aec);
        assert_eq!(saved.aec_ref, "alsa_output.pci");
    }

    #[test]
    fn gain_round_trips_and_defaults_to_unity() {
        let load = |text: &str| Config::from_file(Ok(text.to_owned()));
        assert_eq!(load("model=i10").gain_db, 0.);
        assert_eq!(load("gain_db=NaN").gain_db, 0.);
        assert_eq!(load("gain_db=12").gain_db, 6.);
        assert_eq!(load("gain_db=-12").gain_db, -6.);
        let config = load("gain_db=-2.3");
        assert_eq!(load(&config.serialize()).gain_db, -2.3);
    }

    #[test]
    fn only_a_missing_config_enables_the_first_microphone() {
        let first = Config::from_file(Err(std::io::ErrorKind::NotFound.into()));
        assert!(!first.show_all_devices);
        assert!(first.english);
        assert!(first.slots[0].enabled && !first.slots[0].sink);
        assert_eq!(first.slots[0].name, tr("title"));
        assert!(first.slots[1..]
            .iter()
            .all(|s| !s.enabled && s.name.is_empty()));

        let empty = Config::from_file(Ok(String::new()));
        assert!(empty.slots.iter().all(|s| !s.enabled && s.name.is_empty()));
        let saved = Config::from_file(Ok(
            "show_all_devices=1\ndev2.enabled=1\ndev2.kind=sink".into()
        ));
        assert!(saved.show_all_devices);
        assert!(!saved.slots[0].enabled && saved.slots[0].name.is_empty());
        assert!(saved.slots[1].enabled && saved.slots[1].sink);
    }

    #[test]
    fn english_is_the_default_and_saved_spanish_is_preserved() {
        let load = |text: &str| Config::from_file(Ok(text.to_owned()));
        assert!(load("").english);
        assert!(load("language=en").english);
        assert!(load("language=unknown").english);
        let spanish = load("language=es");
        assert!(!spanish.english);
        assert!(!load(&spanish.serialize()).english);
    }

    #[test]
    fn duplicate_labels_keep_distinct_targets() {
        let node = |name: &str, label: &str| Node {
            name: name.into(),
            label: label.into(),
            input: true,
            virtual_node: false,
            monitor: false,
        };
        let nodes = [
            node("mic.a", "USB/Mic"),
            node("mic.b", "Other"),
            node("mic.c", "USB|Mic"),
        ];
        let list = device_list(&nodes, true, &Config::default());
        assert_eq!(list.labels, ["USB Mic", "Other", "USB Mic (2)"]);
        let monitors = [Node {
            name: "alsa_output.pci.monitor".into(),
            label: "Built-in".into(),
            input: true,
            virtual_node: false,
            monitor: true,
        }];
        assert!(device_list(&monitors, true, &Config::default())
            .keys
            .is_empty());
        let shown = Config {
            show_all_devices: true,
            ..Config::default()
        };
        assert_eq!(
            device_list(&monitors, true, &shown).labels,
            ["Monitor: Built-in"]
        );
        assert_eq!(selected(3, &list.keys), "mic.c");
        assert_eq!(selection_index(&list.keys, "mic.a"), 1);
    }

    #[test]
    fn virtual_outputs_remain_selectable_when_saved() {
        let nodes = [Node {
            name: "sink".into(),
            label: "Virtual".into(),
            input: false,
            virtual_node: true,
            monitor: false,
        }];
        let mut config = Config::default();
        assert_eq!(device_list(&nodes, false, &config).keys, [DEFAULT_MONITOR]);
        config.show_all_devices = true;
        assert_eq!(
            device_list(&nodes, false, &config).keys,
            [DEFAULT_MONITOR, "sink"]
        );
        config.show_all_devices = false;
        config.slots[0].monitor = "sink".into();
        assert_eq!(
            device_list(&nodes, false, &config).keys,
            [DEFAULT_MONITOR, "sink"]
        );
        assert!(device_list(&nodes, true, &config).keys.is_empty());
    }

    #[test]
    fn missing_explicit_targets_do_not_become_defaults() {
        let config = Config::from_file(Ok(
            "input=mic.old\ndev1.monitor=sink.old\ndev1.enabled=1\ndev1.kind=sink".into(),
        ));
        let inputs = device_list(&[], true, &config);
        assert_eq!(
            selected(selection_index(&inputs.keys, &config.input), &inputs.keys),
            "mic.old"
        );
        let outputs = device_list(&[], false, &config);
        assert_eq!(outputs.keys, [DEFAULT_MONITOR, "sink.old"]);
        assert!(
            matches!(&config.devices()[0].kind,audio::Kind::Sink(audio::MonitorTarget::Device(name)) if name=="sink.old")
        );
    }

    #[test]
    fn monitor_values_round_trip_independently_of_labels() {
        let keys = [
            DEFAULT_MONITOR.to_owned(),
            "System default".to_owned(),
            "Predeterminado del sistema".to_owned(),
        ];
        for (index, value) in [
            "",
            "@default",
            "System default",
            "Predeterminado del sistema",
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(selection_index(&keys, value), index as i32);
            assert_eq!(selected(index as i32, &keys), *value);
        }
    }

    #[test]
    fn output_only_ignores_disabled_microphones() {
        let mut config = Config::default();
        config.slots[5] = Slot {
            enabled: true,
            sink: true,
            monitor: "@default".into(),
            ..Slot::default()
        };
        assert!(!config.has_mic());
        let devices = config.devices();
        assert_eq!(devices[0].slot, 6);
        assert!(matches!(
            devices[0].kind,
            audio::Kind::Sink(audio::MonitorTarget::SystemDefault)
        ));
        config.slots[2].enabled = true;
        assert!(config.has_mic());
    }
}
