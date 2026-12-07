mod als;
mod config;
mod devices;
mod upower_kbd_backlight;

use als::{AmbientLightSensor, IioLightSensor, map_illuminance_to_brightness};
use config::{CliAction, Config, Mode, parse_args_from};
use devices::{
    BusKind, DeviceKind, discover_input_devices, resolve_device_spec, select_default_keyboard,
};
use evdev::{Device, EventType};
use log::{debug, error, warn};
use std::collections::HashMap;
use std::env;
use std::fs;
use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc::{self, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use upower_kbd_backlight::{Backlight, KbdBacklightProxyBlocking};
use zbus::blocking::Connection;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const TICK_INTERVAL: Duration = Duration::from_millis(100);
const RAMP_UP_DELAY: Duration = Duration::from_millis(250);
const HW_SYNC_TICKS: u8 = 10;
const ALS_POLL_TICKS: u8 = 10;
const DEVICE_POLL_TICKS: u8 = 10;
const ENXIO: i32 = 6;
const ENODEV: i32 = 19;

struct BacklightController {
    mode: Mode,
    target_brightness: i32,
    als_low: f64,
    als_high: f64,
    als_hysteresis: f64,
    timeout: Duration,
    dim_timeout: Duration,
    dim: bool,
    lazy: bool,
    desired_brightness: i32,
    current_brightness: Option<i32>,
    als_target: Option<i32>,
    is_active: bool,
    last_event_ts: Instant,
    ramp_started_at: Option<Instant>,
    hw_ticks: u8,
    als_ticks: u8,
}

impl BacklightController {
    fn new(config: &Config, now: Instant) -> Self {
        let timeout = Duration::from_secs(config.timeout);
        let dim_timeout = config
            .dim_timeout
            .map(Duration::from_secs)
            .unwrap_or(timeout / 2);

        Self {
            mode: config.mode,
            target_brightness: config.brightness,
            als_low: config.als_low,
            als_high: config.als_high,
            als_hysteresis: config.als_hysteresis,
            timeout,
            dim_timeout,
            dim: config.dim,
            lazy: config.lazy,
            desired_brightness: 0,
            current_brightness: None,
            als_target: None,
            is_active: false,
            last_event_ts: now,
            ramp_started_at: None,
            hw_ticks: 0,
            // Poll ALS immediately on the first tick
            als_ticks: ALS_POLL_TICKS,
        }
    }

    fn poll_als<A: AmbientLightSensor>(&mut self, als: Option<&A>) {
        if !self.mode.uses_als() {
            return;
        }
        if self.als_ticks >= ALS_POLL_TICKS {
            if let Some(sensor) = als {
                match sensor.read_illuminance() {
                    Ok(lux) => {
                        let level = map_illuminance_to_brightness(
                            lux,
                            self.als_target,
                            self.target_brightness,
                            self.als_low,
                            self.als_high,
                            self.als_hysteresis,
                        );
                        debug!("ALS illuminance: {lux:.1} -> target level {level}");
                        self.als_target = Some(level);
                    }
                    Err(e) => {
                        warn!("Failed to read ambient light sensor: {e}");
                    }
                }
            }
            self.als_ticks = 0;
        } else {
            self.als_ticks += 1;
        }
    }

    fn tick<B: Backlight, A: AmbientLightSensor>(
        &mut self,
        now: Instant,
        input_event: bool,
        backlight: &B,
        als: Option<&A>,
    ) {
        self.poll_als(als);

        debug!(
            "mode: {:?}, e: {}, b: {}, current: {:?}, als_target: {:?}, elapsed: {:?}",
            self.mode,
            input_event,
            self.desired_brightness,
            self.current_brightness,
            self.als_target,
            now.saturating_duration_since(self.last_event_ts)
        );

        match self.mode {
            Mode::Als => {
                self.desired_brightness = self.als_target.unwrap_or(0);
            }
            Mode::Input | Mode::Both => {
                let effective_target = if self.mode.uses_als() {
                    self.als_target.unwrap_or(self.target_brightness)
                } else {
                    self.target_brightness
                };

                if input_event {
                    self.is_active = true;
                    self.last_event_ts = now;
                } else if self.is_active
                    && now.saturating_duration_since(self.last_event_ts) >= self.timeout
                {
                    self.is_active = false;
                }

                if !self.is_active || effective_target == 0 {
                    self.desired_brightness = 0;
                    self.ramp_started_at = None;
                } else {
                    let elapsed = now.saturating_duration_since(self.last_event_ts);
                    if self.dim && effective_target > 1 && elapsed >= self.dim_timeout {
                        self.desired_brightness = 1;
                        self.ramp_started_at = None;
                    } else if let Some(ramp_start) = self.ramp_started_at {
                        if effective_target == 1
                            || now.saturating_duration_since(ramp_start) >= RAMP_UP_DELAY
                        {
                            self.desired_brightness = effective_target;
                            self.ramp_started_at = None;
                        }
                    } else if self.current_brightness.unwrap_or(0) == 0 {
                        self.desired_brightness = 1;
                        if effective_target > 1 {
                            self.ramp_started_at = Some(now);
                        }
                    } else {
                        self.desired_brightness = effective_target;
                    }
                }
            }
        }

        // Periodically verify actual hardware brightness (e.g. after standby) unless --lazy is set
        if !self.lazy {
            if self.hw_ticks >= HW_SYNC_TICKS {
                match backlight.get_brightness() {
                    Ok(actual_brightness) => {
                        if Some(actual_brightness) != self.current_brightness {
                            if let Some(expected) = self.current_brightness {
                                println!(
                                    "Actual brightness differs: {actual_brightness} != {expected}"
                                );
                            }
                            self.current_brightness = Some(actual_brightness);
                        }
                    }
                    Err(e) => {
                        warn!("Failed to read hardware brightness: {e}");
                    }
                }
                self.hw_ticks = 0;
            } else {
                self.hw_ticks += 1;
            }
        }

        if Some(self.desired_brightness) != self.current_brightness {
            println!("Setting brightness to {}", self.desired_brightness);
            match backlight.set_brightness(self.desired_brightness) {
                Ok(()) => self.current_brightness = Some(self.desired_brightness),
                Err(e) => error!(
                    "Failed to set brightness to {}: {e}",
                    self.desired_brightness
                ),
            }
        }
    }
}

fn is_wakeup_event(event_type: EventType) -> bool {
    matches!(
        event_type,
        EventType::KEY | EventType::RELATIVE | EventType::ABSOLUTE
    )
}

fn is_device_missing_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || matches!(err.raw_os_error(), Some(ENXIO | ENODEV))
}

enum InputMessage {
    Activity,
    Disconnected(usize),
}

enum OpenOutcome {
    Opened { canonical_path: String },
    AlreadyMonitored,
}

enum OpenDeviceError {
    NotConnected,
    Other(String),
}

trait InputBackend {
    fn open_and_spawn(
        &self,
        spec: &str,
        slot: usize,
        active_paths: &[&str],
        tx: &mpsc::Sender<InputMessage>,
    ) -> Result<OpenOutcome, OpenDeviceError>;
}

struct EvdevBackend;

impl InputBackend for EvdevBackend {
    fn open_and_spawn(
        &self,
        spec: &str,
        slot: usize,
        active_paths: &[&str],
        tx: &mpsc::Sender<InputMessage>,
    ) -> Result<OpenOutcome, OpenDeviceError> {
        let Some(device_path) = resolve_device_spec(spec).map_err(OpenDeviceError::Other)? else {
            return Err(OpenDeviceError::NotConnected);
        };

        let canonical_path = match fs::canonicalize(&device_path) {
            Ok(path) => path.to_string_lossy().into_owned(),
            Err(e) if is_device_missing_error(&e) => return Err(OpenDeviceError::NotConnected),
            Err(_) => device_path.clone(),
        };

        if active_paths.iter().any(|&p| p == canonical_path) {
            return Ok(OpenOutcome::AlreadyMonitored);
        }

        let device = match Device::open(&device_path) {
            Ok(device) => device,
            Err(e) if is_device_missing_error(&e) => return Err(OpenDeviceError::NotConnected),
            Err(e) => {
                return Err(OpenDeviceError::Other(format!(
                    "Failed to open input device '{device_path}': {e}"
                )));
            }
        };

        print_device_info(&device_path, &device);
        spawn_input_handle(slot, device_path, device, tx.clone());
        Ok(OpenOutcome::Opened { canonical_path })
    }
}

fn print_device_info(device_path: &str, device: &Device) {
    let id = device.input_id();
    println!("Monitoring input device: {device_path}");
    println!(
        "  Input device ID: bus 0x{:x} vendor 0x{:x} product 0x{:x} version 0x{:x}",
        id.bus_type().0,
        id.vendor(),
        id.product(),
        id.version()
    );
    println!("  Input device name: \"{}\"", device.name().unwrap_or(""));
    println!("  Phys location: {}", device.physical_path().unwrap_or(""));
}

fn spawn_input_handle(
    slot: usize,
    device_path: String,
    mut device: Device,
    tx: mpsc::Sender<InputMessage>,
) {
    thread::spawn(move || {
        loop {
            match device.fetch_events() {
                Ok(events) => {
                    let has_activity = events
                        .into_iter()
                        .any(|ev| is_wakeup_event(ev.event_type()));
                    if has_activity && tx.send(InputMessage::Activity).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    if e.kind() == io::ErrorKind::Interrupted
                        || e.kind() == io::ErrorKind::WouldBlock
                    {
                        debug!("Transient device event error on '{device_path}': {e}");
                        continue;
                    }
                    if is_device_missing_error(&e) {
                        debug!("Input device '{device_path}' disconnected: {e}");
                    } else {
                        warn!("Input device '{device_path}' error: {e}");
                    }
                    let _ = tx.send(InputMessage::Disconnected(slot));
                    break;
                }
            }
        }
    });
}

struct WatchedDevice {
    spec: String,
    active_canonical: Option<String>,
    notified_missing: bool,
}

struct InputMonitor {
    slots: Vec<WatchedDevice>,
    tx: mpsc::Sender<InputMessage>,
    rx: mpsc::Receiver<InputMessage>,
    poll_ticks: u8,
}

impl InputMonitor {
    fn new<B: InputBackend>(specs: &[String], backend: &B) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel();
        let slots = specs
            .iter()
            .map(|spec| WatchedDevice {
                spec: spec.clone(),
                active_canonical: None,
                notified_missing: false,
            })
            .collect();

        let mut monitor = Self {
            slots,
            tx,
            rx,
            poll_ticks: 0,
        };
        monitor.attach_disconnected(backend, true)?;
        Ok(monitor)
    }

    fn poll_events<B: InputBackend>(&mut self, backend: &B) -> bool {
        let mut input_event = false;
        loop {
            match self.rx.try_recv() {
                Ok(InputMessage::Activity) => input_event = true,
                Ok(InputMessage::Disconnected(slot_idx)) => {
                    if let Some(slot) = self.slots.get_mut(slot_idx)
                        && slot.active_canonical.take().is_some()
                    {
                        println!(
                            "Input device '{}' disconnected; waiting for reconnection",
                            slot.spec
                        );
                        slot.notified_missing = true;
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }

        // Only poll for hotplugged devices when at least one configured spec is disconnected
        if self.slots.iter().any(|s| s.active_canonical.is_none()) {
            if self.poll_ticks >= DEVICE_POLL_TICKS {
                let _ = self.attach_disconnected(backend, false);
                self.poll_ticks = 0;
            } else {
                self.poll_ticks += 1;
            }
        } else {
            self.poll_ticks = 0;
        }

        input_event
    }

    fn attach_disconnected<B: InputBackend>(
        &mut self,
        backend: &B,
        initial: bool,
    ) -> Result<(), String> {
        for idx in 0..self.slots.len() {
            if self.slots[idx].active_canonical.is_some() {
                continue;
            }

            let spec = self.slots[idx].spec.clone();
            let result = {
                let active_paths: Vec<&str> = self
                    .slots
                    .iter()
                    .filter_map(|s| s.active_canonical.as_deref())
                    .collect();
                backend.open_and_spawn(&spec, idx, &active_paths, &self.tx)
            };

            match result {
                Ok(OpenOutcome::Opened { canonical_path }) => {
                    self.slots[idx].active_canonical = Some(canonical_path);
                    self.slots[idx].notified_missing = false;
                }
                Ok(OpenOutcome::AlreadyMonitored) => {
                    debug!(
                        "Input device '{spec}' resolves to an already monitored device; skipping duplicate"
                    );
                }
                Err(OpenDeviceError::NotConnected) => {
                    if !self.slots[idx].notified_missing {
                        println!("Input device '{spec}' is not connected; waiting for device");
                        self.slots[idx].notified_missing = true;
                    }
                }
                Err(OpenDeviceError::Other(err)) => {
                    if initial {
                        return Err(err);
                    }
                    // On hotplug, transient errors (e.g. udev permission race) should not stop the daemon
                    if !self.slots[idx].notified_missing {
                        warn!("{err}; will retry");
                        self.slots[idx].notified_missing = true;
                    } else {
                        debug!("{err}; will retry");
                    }
                }
            }
        }

        Ok(())
    }
}

fn clamp_target_brightness<B: Backlight>(requested: i32, backlight: &B) -> i32 {
    match backlight.get_max_brightness() {
        Ok(max_brightness) if max_brightness > 0 && requested > max_brightness => {
            eprintln!(
                "Warning: requested brightness {requested} exceeds hardware max {max_brightness}; clamping to {max_brightness}"
            );
            max_brightness
        }
        Ok(max_brightness) => {
            debug!("Hardware max brightness: {max_brightness}");
            requested
        }
        Err(e) => {
            warn!("Could not query hardware max brightness: {e}");
            requested
        }
    }
}

fn run(mut config: Config) -> Result<(), String> {
    debug!("Config: {config:?}");

    let als_sensor = if config.mode.uses_als() {
        let sensor = IioLightSensor::open(&config.als_device)?;
        let initial_lux = sensor.read_illuminance()?;
        println!(
            "Monitoring ambient light sensor: {} (initial reading: {:.1})",
            sensor.path().display(),
            initial_lux
        );
        Some(sensor)
    } else {
        None
    };

    let conn =
        Connection::system().map_err(|e| format!("Failed to connect to system D-Bus: {e}"))?;
    let proxy = KbdBacklightProxyBlocking::new(&conn)
        .map_err(|e| format!("Failed to create UPower KbdBacklight proxy: {e}"))?;

    config.brightness = clamp_target_brightness(config.brightness, &proxy);

    let backend = EvdevBackend;
    let mut input_monitor = if config.mode.uses_input() {
        // Wait briefly so the key-up event from launching in a terminal is ignored
        thread::sleep(Duration::from_millis(100));
        Some(InputMonitor::new(&config.device_files, &backend)?)
    } else {
        None
    };

    let mut controller = BacklightController::new(&config, Instant::now());

    loop {
        thread::sleep(TICK_INTERVAL);

        let input_event = input_monitor
            .as_mut()
            .is_some_and(|monitor| monitor.poll_events(&backend));

        controller.tick(Instant::now(), input_event, &proxy, als_sensor.as_ref());
    }
}

fn find_sysfs_kbd_backlights() -> Vec<(String, Option<String>)> {
    let mut results = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/leds") else {
        return results;
    };
    let mut paths: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();

    for path in paths {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name.contains("kbd_backlight") {
            let max_b = fs::read_to_string(path.join("max_brightness"))
                .ok()
                .map(|s| s.trim().to_string());
            results.push((path.display().to_string(), max_b));
        }
    }
    results
}

fn check_device_access(path: &str) -> &'static str {
    match fs::File::open(path) {
        Ok(_) => "readable",
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            "permission denied (needs root or 'input' group)"
        }
        Err(_) => "unreadable",
    }
}

fn run_hardware_test() -> Result<(), String> {
    println!("tp-auto-kbbl {VERSION} — hardware capability & device test\n");

    // 1. Keyboard backlight (UPower D-Bus + sysfs)
    println!("== Keyboard Backlight ==");
    let mut detected_max_brightness: Option<i32> = None;
    match Connection::system()
        .map_err(|e| format!("D-Bus connection failed: {e}"))
        .and_then(|conn| {
            KbdBacklightProxyBlocking::new(&conn)
                .map_err(|e| format!("UPower proxy failed: {e}"))
                .and_then(|proxy| {
                    let max_b = Backlight::get_max_brightness(&proxy)?;
                    let cur_b = Backlight::get_brightness(&proxy)?;
                    Ok((cur_b, max_b))
                })
        }) {
        Ok((cur_b, max_b)) => {
            detected_max_brightness = Some(max_b);
            println!("  UPower KbdBacklight: OK (current: {cur_b}, max: {max_b})");
        }
        Err(e) => {
            println!("  UPower KbdBacklight: unavailable ({e})");
        }
    }

    let sysfs_leds = find_sysfs_kbd_backlights();
    if sysfs_leds.is_empty() {
        println!("  Sysfs LED:           none found under /sys/class/leds/*kbd_backlight*");
    } else {
        for (path, max_b) in sysfs_leds {
            match max_b {
                Some(max) => println!("  Sysfs LED:           {path} (max_brightness: {max})"),
                None => println!("  Sysfs LED:           {path}"),
            }
        }
    }

    // 2. Ambient light sensors (IIO)
    println!("\n== Ambient Light Sensors (IIO) ==");
    let sensors = IioLightSensor::discover_all();
    if sensors.is_empty() {
        println!("  None found under /sys/bus/iio/devices");
    } else {
        for sensor in &sensors {
            match sensor.read_illuminance() {
                Ok(lux) => println!("  {} (reading: {:.1})", sensor.path().display(), lux),
                Err(e) => println!("  {} (read error: {e})", sensor.path().display()),
            }
        }
    }

    // 3. Input devices
    println!("\n== Interactive Input Devices ==");
    let all_devices = discover_input_devices()?;
    let interactive: Vec<_> = all_devices
        .iter()
        .filter(|d| d.kind.is_interactive())
        .collect();
    let auto_kbd = select_default_keyboard(&all_devices);

    if interactive.is_empty() {
        println!("  No interactive input devices found in /proc/bus/input/devices");
    } else {
        for dev in &interactive {
            let marker = if auto_kbd.is_some_and(|k| k.event_path == dev.event_path) {
                " [auto default]"
            } else {
                ""
            };
            let access = check_device_access(&dev.event_path);
            println!(
                "  [{}, {}] \"{}\"{marker}",
                dev.kind.label(),
                dev.bus.label(),
                dev.name
            );
            println!("    event:   {} ({access})", dev.event_path);
            if let Some(ref by_path) = dev.by_path {
                println!("    by-path: {by_path}");
            }
            if !dev.phys.is_empty() {
                println!("    phys:    {}", dev.phys);
            }
        }
    }

    // 4. Suggested configuration
    println!("\n== Suggested /etc/tp-auto-kbbl.conf ==");
    let suggested_mode = if sensors.is_empty() { "input" } else { "both" };
    println!("  mode = {suggested_mode}");
    if let Some(kbd) = auto_kbd {
        println!("  # Built-in/detected keyboard ({}):", kbd.name);
        println!("  device = {}", kbd.preferred_path());
    } else {
        println!("  device = auto");
    }
    let builtin_pointers: Vec<_> = interactive
        .iter()
        .filter(|d| {
            d.bus == BusKind::BuiltIn
                && matches!(d.kind, DeviceKind::Touchpad | DeviceKind::TrackPoint)
        })
        .collect();
    if !builtin_pointers.is_empty() {
        println!("  # Optional: also wake on built-in touchpad / TrackPoint:");
        for ptr in builtin_pointers {
            println!("  # device = {}  # {}", ptr.preferred_path(), ptr.name);
        }
    }
    if let Some(first_sensor) = sensors.first() {
        let dir = first_sensor
            .path()
            .parent()
            .unwrap_or_else(|| Path::new("auto"));
        println!("  als_device = {}", dir.display());
    }
    if let Some(max_b) = detected_max_brightness.filter(|&b| b > 0) {
        println!("  brightness = {max_b}");
    }

    println!(
        "\nTip: run 'sudo tp-auto-kbbl --test-events' and press keys or touch the touchpad to see live events."
    );
    Ok(())
}

fn run_event_test() -> Result<(), String> {
    let all_devices = discover_input_devices()?;
    let interactive: Vec<_> = all_devices
        .into_iter()
        .filter(|d| d.kind.is_interactive())
        .collect();

    if interactive.is_empty() {
        return Err("No interactive input devices found in /proc/bus/input/devices".to_string());
    }

    let (tx, rx) = mpsc::channel::<(String, String, &'static str, &'static str, &'static str)>();
    let mut opened = 0usize;
    let mut denied = 0usize;

    println!("Opening interactive input devices for live monitoring...");
    for dev_info in interactive {
        match Device::open(&dev_info.event_path) {
            Ok(mut device) => {
                opened += 1;
                println!(
                    "  Watching {} [{} / {}]: \"{}\"",
                    dev_info.event_path,
                    dev_info.kind.label(),
                    dev_info.bus.label(),
                    dev_info.name
                );
                let tx = tx.clone();
                let path = dev_info.event_path;
                let name = dev_info.name;
                let kind_label = dev_info.kind.label();
                let bus_label = dev_info.bus.label();

                thread::spawn(move || {
                    loop {
                        match device.fetch_events() {
                            Ok(events) => {
                                let matched = events
                                    .into_iter()
                                    .find(|ev| is_wakeup_event(ev.event_type()));
                                if let Some(ev) = matched {
                                    let ev_name = match ev.event_type() {
                                        EventType::KEY => "KEY",
                                        EventType::RELATIVE => "RELATIVE",
                                        EventType::ABSOLUTE => "ABSOLUTE",
                                        _ => "OTHER",
                                    };
                                    if tx
                                        .send((
                                            path.clone(),
                                            name.clone(),
                                            kind_label,
                                            bus_label,
                                            ev_name,
                                        ))
                                        .is_err()
                                    {
                                        break;
                                    }
                                }
                            }
                            Err(e)
                                if e.kind() == io::ErrorKind::Interrupted
                                    || e.kind() == io::ErrorKind::WouldBlock =>
                            {
                                continue;
                            }
                            Err(_) => break,
                        }
                    }
                });
            }
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                denied += 1;
            }
            Err(e) => {
                warn!("Skipping '{}': {e}", dev_info.event_path);
            }
        }
    }
    drop(tx);

    if opened == 0 {
        if denied > 0 {
            return Err(
                "Permission denied opening input devices. Re-run with sudo (e.g. 'sudo tp-auto-kbbl --test-events')."
                    .to_string(),
            );
        }
        return Err("Could not open any interactive input devices".to_string());
    }

    println!("\nPress keys or interact with your touchpad/TrackPoint (Ctrl+C to stop):\n");

    let mut last_printed: HashMap<String, Instant> = HashMap::new();
    let throttle = Duration::from_millis(300);

    for (path, name, kind, bus, ev_type) in rx {
        let now = Instant::now();
        let should_print = last_printed
            .get(&path)
            .is_none_or(|prev| now.saturating_duration_since(*prev) >= throttle);
        if should_print {
            println!("  {path} \"{name}\" ({kind}, {bus}) -> {ev_type}");
            last_printed.insert(path, now);
        }
    }

    Ok(())
}

fn main() -> ExitCode {
    env_logger::init();

    let mut args = env::args();
    let program = args.next().unwrap_or_else(|| "tp-auto-kbbl".to_string());

    match parse_args_from(&program, args) {
        Ok(CliAction::Help(usage)) => {
            print!("{usage}");
            ExitCode::SUCCESS
        }
        Ok(CliAction::Version) => {
            println!("{VERSION}");
            ExitCode::SUCCESS
        }
        Ok(CliAction::Test) => match run_hardware_test() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Error: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(CliAction::TestEvents) => match run_event_test() {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Error: {err}");
                ExitCode::FAILURE
            }
        },
        Ok(CliAction::Run(config)) => match run(config) {
            Ok(()) => ExitCode::SUCCESS,
            Err(err) => {
                eprintln!("Error: {err}");
                ExitCode::FAILURE
            }
        },
        Err(err) => {
            eprintln!("Error: {err}");
            eprintln!("Try '{program} --help' for more information.");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::{
        DEFAULT_ALS_DEVICE, DEFAULT_ALS_HIGH, DEFAULT_ALS_HYSTERESIS, DEFAULT_ALS_LOW,
        DEFAULT_DEVICE,
    };
    use std::cell::{Cell, RefCell};

    struct MockBacklight {
        max_brightness: Result<i32, String>,
        hw_brightness: Cell<i32>,
        fail_next_set: Cell<bool>,
        get_calls: Cell<usize>,
        set_history: RefCell<Vec<i32>>,
    }

    impl MockBacklight {
        fn new(max_brightness: i32, initial_brightness: i32) -> Self {
            Self {
                max_brightness: Ok(max_brightness),
                hw_brightness: Cell::new(initial_brightness),
                fail_next_set: Cell::new(false),
                get_calls: Cell::new(0),
                set_history: RefCell::new(Vec::new()),
            }
        }

        fn history(&self) -> Vec<i32> {
            self.set_history.borrow().clone()
        }
    }

    impl Backlight for MockBacklight {
        fn get_max_brightness(&self) -> Result<i32, String> {
            self.max_brightness.clone()
        }

        fn get_brightness(&self) -> Result<i32, String> {
            self.get_calls.set(self.get_calls.get() + 1);
            Ok(self.hw_brightness.get())
        }

        fn set_brightness(&self, value: i32) -> Result<(), String> {
            if self.fail_next_set.replace(false) {
                return Err("simulated D-Bus error".to_string());
            }
            self.hw_brightness.set(value);
            self.set_history.borrow_mut().push(value);
            Ok(())
        }
    }

    struct MockAls {
        lux: Cell<f64>,
        fail_reads: Cell<bool>,
        read_calls: Cell<usize>,
    }

    impl MockAls {
        fn new(lux: f64) -> Self {
            Self {
                lux: Cell::new(lux),
                fail_reads: Cell::new(false),
                read_calls: Cell::new(0),
            }
        }
    }

    impl AmbientLightSensor for MockAls {
        fn read_illuminance(&self) -> Result<f64, String> {
            self.read_calls.set(self.read_calls.get() + 1);
            if self.fail_reads.get() {
                return Err("simulated ALS read error".to_string());
            }
            Ok(self.lux.get())
        }
    }

    struct MockInputBackend {
        devices: RefCell<HashMap<String, Result<String, &'static str>>>,
        open_calls: Cell<usize>,
        senders: RefCell<HashMap<usize, mpsc::Sender<InputMessage>>>,
    }

    impl MockInputBackend {
        fn new() -> Self {
            Self {
                devices: RefCell::new(HashMap::new()),
                open_calls: Cell::new(0),
                senders: RefCell::new(HashMap::new()),
            }
        }

        fn attach(&self, spec: &str, canonical: &str) {
            self.devices
                .borrow_mut()
                .insert(spec.to_string(), Ok(canonical.to_string()));
        }

        fn detach(&self, spec: &str) {
            self.devices.borrow_mut().remove(spec);
        }

        fn fail_with(&self, spec: &str, err: &'static str) {
            self.devices.borrow_mut().insert(spec.to_string(), Err(err));
        }

        fn send(&self, slot: usize, msg: InputMessage) {
            self.senders
                .borrow()
                .get(&slot)
                .expect("slot not opened")
                .send(msg)
                .unwrap();
        }
    }

    impl InputBackend for MockInputBackend {
        fn open_and_spawn(
            &self,
            spec: &str,
            slot: usize,
            active_paths: &[&str],
            tx: &mpsc::Sender<InputMessage>,
        ) -> Result<OpenOutcome, OpenDeviceError> {
            self.open_calls.set(self.open_calls.get() + 1);
            let entry = self.devices.borrow().get(spec).cloned();
            match entry {
                None => Err(OpenDeviceError::NotConnected),
                Some(Err(err)) => Err(OpenDeviceError::Other(err.to_string())),
                Some(Ok(canonical_path)) => {
                    if active_paths.iter().any(|&p| p == canonical_path) {
                        return Ok(OpenOutcome::AlreadyMonitored);
                    }
                    self.senders.borrow_mut().insert(slot, tx.clone());
                    Ok(OpenOutcome::Opened { canonical_path })
                }
            }
        }
    }

    fn test_config(mode: Mode, brightness: i32, timeout: u64, dim: bool, lazy: bool) -> Config {
        Config {
            mode,
            device_files: vec![DEFAULT_DEVICE.to_string()],
            als_device: DEFAULT_ALS_DEVICE.to_string(),
            als_low: DEFAULT_ALS_LOW,
            als_high: DEFAULT_ALS_HIGH,
            als_hysteresis: DEFAULT_ALS_HYSTERESIS,
            brightness,
            timeout,
            dim_timeout: None,
            dim,
            lazy,
        }
    }

    #[test]
    fn wakeup_events_include_keyboard_pointer_and_touchpad_only() {
        assert!(is_wakeup_event(EventType::KEY));
        assert!(is_wakeup_event(EventType::RELATIVE));
        assert!(is_wakeup_event(EventType::ABSOLUTE));

        assert!(!is_wakeup_event(EventType::SYNCHRONIZATION));
        assert!(!is_wakeup_event(EventType::LED));
        assert!(!is_wakeup_event(EventType::MISC));
        assert!(!is_wakeup_event(EventType::SWITCH));
    }

    #[test]
    fn identifies_missing_device_errors() {
        assert!(is_device_missing_error(&io::Error::from(
            io::ErrorKind::NotFound
        )));
        assert!(is_device_missing_error(&io::Error::from_raw_os_error(
            ENODEV
        )));
        assert!(is_device_missing_error(&io::Error::from_raw_os_error(
            ENXIO
        )));
        assert!(!is_device_missing_error(&io::Error::from(
            io::ErrorKind::PermissionDenied
        )));
    }

    #[test]
    fn missing_device_at_startup_does_not_fail_and_hotplugs_later() {
        let backend = MockInputBackend::new();
        backend.attach("/dev/input/event0", "/dev/input/event0");

        let specs = vec![
            "/dev/input/event0".to_string(),
            "/dev/input/by-id/usb-kbd".to_string(),
        ];
        let mut monitor = InputMonitor::new(&specs, &backend).unwrap();

        // Connected device works immediately
        backend.send(0, InputMessage::Activity);
        assert!(monitor.poll_events(&backend));

        // Hotplug the second device
        backend.attach("/dev/input/by-id/usb-kbd", "/dev/input/event19");
        for _ in 0..=DEVICE_POLL_TICKS {
            assert!(!monitor.poll_events(&backend));
        }

        backend.send(1, InputMessage::Activity);
        assert!(monitor.poll_events(&backend));

        // Once all devices are connected, no further open attempts occur
        let calls_after_attach = backend.open_calls.get();
        for _ in 0..=(DEVICE_POLL_TICKS * 2) {
            assert!(!monitor.poll_events(&backend));
        }
        assert_eq!(backend.open_calls.get(), calls_after_attach);
    }

    #[test]
    fn disconnected_device_reconnects_on_hotplug() {
        let backend = MockInputBackend::new();
        backend.attach("/dev/input/by-id/usb-mouse", "/dev/input/event17");

        let specs = vec!["/dev/input/by-id/usb-mouse".to_string()];
        let mut monitor = InputMonitor::new(&specs, &backend).unwrap();

        // Unplug the only configured device
        backend.detach("/dev/input/by-id/usb-mouse");
        backend.send(0, InputMessage::Disconnected(0));
        assert!(!monitor.poll_events(&backend));

        // Replug under a new event node
        backend.attach("/dev/input/by-id/usb-mouse", "/dev/input/event21");
        for _ in 0..=DEVICE_POLL_TICKS {
            assert!(!monitor.poll_events(&backend));
        }

        backend.send(0, InputMessage::Activity);
        assert!(monitor.poll_events(&backend));
    }

    #[test]
    fn startup_fails_on_non_missing_error_but_runtime_retries() {
        let backend = MockInputBackend::new();
        backend.fail_with("/dev/input/event0", "permission denied");

        let specs = vec!["/dev/input/event0".to_string()];
        assert!(InputMonitor::new(&specs, &backend).is_err());

        // Transient permission error during runtime hotplug retries instead of failing
        let hotplug_backend = MockInputBackend::new();
        let mut monitor = InputMonitor::new(&specs, &hotplug_backend).unwrap();

        hotplug_backend.fail_with("/dev/input/event0", "transient udev permission error");
        for _ in 0..=DEVICE_POLL_TICKS {
            assert!(!monitor.poll_events(&hotplug_backend));
        }

        hotplug_backend.attach("/dev/input/event0", "/dev/input/event0");
        for _ in 0..=DEVICE_POLL_TICKS {
            assert!(!monitor.poll_events(&hotplug_backend));
        }

        hotplug_backend.send(0, InputMessage::Activity);
        assert!(monitor.poll_events(&hotplug_backend));
    }

    #[test]
    fn duplicate_canonical_device_is_not_opened_twice() {
        let backend = MockInputBackend::new();
        backend.attach("auto", "/dev/input/event0");
        backend.attach("/dev/input/by-path/kbd", "/dev/input/event0");

        let specs = vec!["auto".to_string(), "/dev/input/by-path/kbd".to_string()];
        let _monitor = InputMonitor::new(&specs, &backend).unwrap();

        assert_eq!(backend.senders.borrow().len(), 1);
    }

    #[test]
    fn clamp_target_brightness_respects_hardware_max() {
        let bl = MockBacklight::new(2, 0);
        assert_eq!(clamp_target_brightness(3, &bl), 2);
        assert_eq!(clamp_target_brightness(2, &bl), 2);
        assert_eq!(clamp_target_brightness(1, &bl), 1);

        let err_bl = MockBacklight {
            max_brightness: Err("unavailable".to_string()),
            ..MockBacklight::new(2, 0)
        };
        assert_eq!(clamp_target_brightness(2, &err_bl), 2);
    }

    #[test]
    fn initial_tick_turns_backlight_off_once() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 15, true, true);
        let bl = MockBacklight::new(2, 2);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        ctrl.tick(
            start + Duration::from_millis(200),
            false,
            &bl,
            None::<&MockAls>,
        );

        assert_eq!(bl.history(), vec![0]);
    }

    #[test]
    fn single_key_event_ramps_from_off_to_target() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 15, true, true);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0]);

        let t_press = start + Duration::from_millis(200);
        ctrl.tick(t_press, true, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1]);

        ctrl.tick(
            t_press + Duration::from_millis(200),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1]);

        ctrl.tick(t_press + RAMP_UP_DELAY, false, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1, 2]);
    }

    #[test]
    fn brightness_one_does_not_need_ramp() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 1, 10, true, true);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        let t_press = start + Duration::from_millis(200);
        ctrl.tick(t_press, true, &bl, None::<&MockAls>);
        ctrl.tick(
            t_press + Duration::from_secs(5),
            false,
            &bl,
            None::<&MockAls>,
        );
        ctrl.tick(
            t_press + Duration::from_secs(10),
            false,
            &bl,
            None::<&MockAls>,
        );

        assert_eq!(bl.history(), vec![0, 1, 0]);
    }

    #[test]
    fn dims_at_half_timeout_and_turns_off_at_timeout() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 10, true, true);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        let t_press = start + Duration::from_millis(200);
        ctrl.tick(t_press, true, &bl, None::<&MockAls>);
        ctrl.tick(t_press + RAMP_UP_DELAY, false, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1, 2]);

        ctrl.tick(
            t_press + Duration::from_secs(4),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2]);

        ctrl.tick(
            t_press + Duration::from_secs(5),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 1]);

        ctrl.tick(
            t_press + Duration::from_secs(9),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 1]);

        ctrl.tick(
            t_press + Duration::from_secs(10),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 1, 0]);
    }

    #[test]
    fn dims_at_custom_dim_timeout_and_turns_off_at_timeout() {
        let start = Instant::now();
        let mut cfg = test_config(Mode::Input, 2, 20, true, true);
        cfg.dim_timeout = Some(4);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        let t_press = start + Duration::from_millis(200);
        ctrl.tick(t_press, true, &bl, None::<&MockAls>);
        ctrl.tick(t_press + RAMP_UP_DELAY, false, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1, 2]);

        ctrl.tick(
            t_press + Duration::from_secs(3),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2]);

        ctrl.tick(
            t_press + Duration::from_secs(4),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 1]);

        ctrl.tick(
            t_press + Duration::from_secs(19),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 1]);

        ctrl.tick(
            t_press + Duration::from_secs(20),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 1, 0]);
    }

    #[test]
    fn no_dim_turns_directly_off_at_timeout() {
        let start = Instant::now();
        let mut cfg = test_config(Mode::Input, 2, 10, false, true);
        cfg.dim_timeout = Some(3);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        let t_press = start + Duration::from_millis(200);
        ctrl.tick(t_press, true, &bl, None::<&MockAls>);
        ctrl.tick(t_press + RAMP_UP_DELAY, false, &bl, None::<&MockAls>);

        ctrl.tick(
            t_press + Duration::from_secs(5),
            false,
            &bl,
            None::<&MockAls>,
        );
        ctrl.tick(
            t_press + Duration::from_secs(9),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2]);

        ctrl.tick(
            t_press + Duration::from_secs(10),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0, 1, 2, 0]);
    }

    #[test]
    fn key_event_while_dimmed_immediately_restores_target_brightness() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 10, true, true);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        let t1 = start + Duration::from_millis(200);
        ctrl.tick(t1, true, &bl, None::<&MockAls>);
        ctrl.tick(t1 + RAMP_UP_DELAY, false, &bl, None::<&MockAls>);
        ctrl.tick(t1 + Duration::from_secs(5), false, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1, 2, 1]);

        let t2 = t1 + Duration::from_secs(6);
        ctrl.tick(t2, true, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1, 2, 1, 2]);

        ctrl.tick(t2 + Duration::from_secs(4), false, &bl, None::<&MockAls>);
        assert_eq!(bl.history(), vec![0, 1, 2, 1, 2]);
    }

    #[test]
    fn als_only_mode_tracks_ambient_light_without_input() {
        let start = Instant::now();
        let cfg = test_config(Mode::Als, 2, 15, true, true);
        let bl = MockBacklight::new(2, 0);
        let als = MockAls::new(10.0); // dark -> level 2
        let mut ctrl = BacklightController::new(&cfg, start);

        // First tick polls ALS immediately and sets level 2
        ctrl.tick(start + Duration::from_millis(100), false, &bl, Some(&als));
        assert_eq!(bl.history(), vec![2]);

        // Ambient light becomes medium (50 lux -> level 1) on next poll cycle
        als.lux.set(50.0);
        for i in 2..=12 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                Some(&als),
            );
        }
        assert_eq!(bl.history(), vec![2, 1]);

        // Ambient light becomes bright (100 lux -> level 0)
        als.lux.set(100.0);
        for i in 13..=23 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                Some(&als),
            );
        }
        assert_eq!(bl.history(), vec![2, 1, 0]);
    }

    #[test]
    fn both_mode_keeps_backlight_off_in_bright_light_and_caps_in_dim_light() {
        let start = Instant::now();
        let cfg = test_config(Mode::Both, 2, 10, true, true);
        let bl = MockBacklight::new(2, 0);
        let als = MockAls::new(100.0); // bright -> level 0
        let mut ctrl = BacklightController::new(&cfg, start);

        // Initial tick in bright room -> stays off even when typing
        ctrl.tick(start + Duration::from_millis(100), false, &bl, Some(&als));
        ctrl.tick(start + Duration::from_millis(200), true, &bl, Some(&als));
        assert_eq!(bl.history(), vec![0]);

        // Room gets dim (50 lux -> max level 1) while still within timeout
        als.lux.set(50.0);
        for i in 3..=13 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                Some(&als),
            );
        }
        assert_eq!(bl.history(), vec![0, 1]);

        // Room gets dark (5 lux -> max level 2) on next poll while still active
        als.lux.set(5.0);
        for i in 14..=24 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                Some(&als),
            );
        }
        assert_eq!(bl.history(), vec![0, 1, 2]);

        // After timeout elapses -> turns off even in the dark
        ctrl.tick(start + Duration::from_secs(12), false, &bl, Some(&als));
        assert_eq!(bl.history(), vec![0, 1, 2, 0]);
    }

    #[test]
    fn als_mode_keeps_last_level_on_transient_sensor_error() {
        let start = Instant::now();
        let cfg = test_config(Mode::Als, 2, 15, true, true);
        let bl = MockBacklight::new(2, 0);
        let als = MockAls::new(5.0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(start + Duration::from_millis(100), false, &bl, Some(&als));
        assert_eq!(bl.history(), vec![2]);

        als.fail_reads.set(true);
        for i in 2..=15 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                Some(&als),
            );
        }
        // Did not crash or reset brightness to 0
        assert_eq!(bl.history(), vec![2]);
    }

    #[test]
    fn non_lazy_detects_hardware_drift_and_resyncs() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 15, true, false);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0]);

        bl.hw_brightness.set(2);

        for i in 2..=12 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                None::<&MockAls>,
            );
        }

        assert!(bl.get_calls.get() >= 1);
        assert_eq!(bl.history(), vec![0, 0]);
    }

    #[test]
    fn lazy_never_polls_hardware_brightness() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 15, true, true);
        let bl = MockBacklight::new(2, 0);
        let mut ctrl = BacklightController::new(&cfg, start);

        for i in 1..=25 {
            ctrl.tick(
                start + Duration::from_millis(100 * i),
                false,
                &bl,
                None::<&MockAls>,
            );
        }

        assert_eq!(bl.get_calls.get(), 0);
    }

    #[test]
    fn retries_after_transient_dbus_set_error() {
        let start = Instant::now();
        let cfg = test_config(Mode::Input, 2, 15, true, true);
        let bl = MockBacklight::new(2, 2);
        bl.fail_next_set.set(true);
        let mut ctrl = BacklightController::new(&cfg, start);

        ctrl.tick(
            start + Duration::from_millis(100),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), Vec::<i32>::new());

        ctrl.tick(
            start + Duration::from_millis(200),
            false,
            &bl,
            None::<&MockAls>,
        );
        assert_eq!(bl.history(), vec![0]);
    }
}
