use getopts::Options;
use log::debug;
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub const DEFAULT_CONFIG_PATH: &str = "/etc/tp-auto-kbbl.conf";
pub const DEFAULT_DEVICE: &str = "auto";
pub const DEFAULT_BRIGHTNESS: i32 = 2;
pub const DEFAULT_TIMEOUT_SECS: u64 = 15;
pub const DEFAULT_DIM: bool = true;
pub const DEFAULT_LAZY: bool = false;
pub const DEFAULT_MODE: Mode = Mode::Input;
pub const DEFAULT_ALS_DEVICE: &str = "auto";
pub const DEFAULT_ALS_LOW: f64 = 20.0;
pub const DEFAULT_ALS_HIGH: f64 = 80.0;
pub const DEFAULT_ALS_HYSTERESIS: f64 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Input,
    Als,
    Both,
}

impl Mode {
    pub fn uses_input(self) -> bool {
        matches!(self, Self::Input | Self::Both)
    }

    pub fn uses_als(self) -> bool {
        matches!(self, Self::Als | Self::Both)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    pub mode: Mode,
    pub device_files: Vec<String>,
    pub als_device: String,
    pub als_low: f64,
    pub als_high: f64,
    pub als_hysteresis: f64,
    pub brightness: i32,
    pub timeout: u64,
    pub dim_timeout: Option<u64>,
    pub dim: bool,
    pub lazy: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct PartialConfig {
    pub mode: Option<Mode>,
    pub device_files: Option<Vec<String>>,
    pub als_device: Option<String>,
    pub als_low: Option<f64>,
    pub als_high: Option<f64>,
    pub als_hysteresis: Option<f64>,
    pub brightness: Option<i32>,
    pub timeout: Option<u64>,
    pub dim_timeout: Option<u64>,
    pub dim: Option<bool>,
    pub lazy: Option<bool>,
}

#[derive(Debug, PartialEq)]
pub enum CliAction {
    Run(Config),
    Test,
    TestEvents,
    Help(String),
    Version,
}

impl Config {
    fn from_layers(file: PartialConfig, cli: PartialConfig) -> Result<Self, String> {
        let als_low = cli.als_low.or(file.als_low).unwrap_or(DEFAULT_ALS_LOW);
        let als_high = cli.als_high.or(file.als_high).unwrap_or(DEFAULT_ALS_HIGH);
        if als_high <= als_low {
            return Err(format!(
                "Invalid ALS thresholds: als_high ({als_high}) must be greater than als_low ({als_low})"
            ));
        }
        let timeout = cli.timeout.or(file.timeout).unwrap_or(DEFAULT_TIMEOUT_SECS);
        let dim_timeout = cli.dim_timeout.or(file.dim_timeout);
        if let Some(dt) = dim_timeout
            && dt >= timeout
        {
            return Err(format!(
                "Invalid dim timeout: dim_timeout ({dt}) must be less than timeout ({timeout})"
            ));
        }

        Ok(Self {
            mode: cli.mode.or(file.mode).unwrap_or(DEFAULT_MODE),
            device_files: cli
                .device_files
                .or(file.device_files)
                .unwrap_or_else(|| vec![DEFAULT_DEVICE.to_string()]),
            als_device: cli
                .als_device
                .or(file.als_device)
                .unwrap_or_else(|| DEFAULT_ALS_DEVICE.to_string()),
            als_low,
            als_high,
            als_hysteresis: cli
                .als_hysteresis
                .or(file.als_hysteresis)
                .unwrap_or(DEFAULT_ALS_HYSTERESIS),
            brightness: cli
                .brightness
                .or(file.brightness)
                .unwrap_or(DEFAULT_BRIGHTNESS),
            timeout,
            dim_timeout,
            dim: cli.dim.or(file.dim).unwrap_or(DEFAULT_DIM),
            lazy: cli.lazy.or(file.lazy).unwrap_or(DEFAULT_LAZY),
        })
    }
}

fn build_options() -> Options {
    let mut opts = Options::new();
    opts.optflag("h", "help", "prints this help message");
    opts.optflag("v", "version", "prints the version");
    opts.optflag(
        "",
        "test",
        "check hardware capabilities and list detected input/ALS devices",
    );
    opts.optflag(
        "",
        "test-events",
        "listen to all detected input devices and print live activity",
    );
    opts.optopt(
        "c",
        "config",
        "path to config file (default: /etc/tp-auto-kbbl.conf)",
        "FILE",
    );
    opts.optopt(
        "m",
        "mode",
        "trigger mode: input, als, or both (default: input)",
        "MODE",
    );
    opts.optflag("n", "no-dim", "don't dim before bg turns off");
    opts.optflag("l", "lazy", "don't check actual hw brightness state");
    opts.optmulti(
        "d",
        "device",
        "input device file(s) or 'auto' (repeatable or comma-separated)",
        "DEVICE",
    );
    opts.optopt(
        "a",
        "als-device",
        "ambient light sensor IIO dir/file or 'auto'",
        "PATH",
    );
    opts.optopt(
        "",
        "als-low",
        "illuminance below which max target brightness is used (default: 20)",
        "LUX",
    );
    opts.optopt(
        "",
        "als-high",
        "illuminance at/above which backlight turns off (default: 80)",
        "LUX",
    );
    opts.optopt(
        "",
        "als-hysteresis",
        "hysteresis margin around ALS thresholds (default: 5)",
        "LUX",
    );
    opts.optopt(
        "b",
        "brightness",
        "target keyboard brightness (1-2)",
        "BRIGHTNESS",
    );
    opts.optopt(
        "t",
        "timeout",
        "time before the bg light turns off",
        "TIMEOUT",
    );
    opts.optopt(
        "",
        "dim-timeout",
        "time before the bg light dims (default: timeout / 2)",
        "TIMEOUT",
    );
    opts
}

fn parse_value_token(raw: &str) -> Result<&str, String> {
    let trimmed = raw.trim_start();
    if let Some(quote) = trimmed.chars().next().filter(|&c| c == '"' || c == '\'') {
        let rest = &trimmed[quote.len_utf8()..];
        let Some(end_idx) = rest.find(quote) else {
            return Err(format!("unterminated {quote} quote"));
        };
        let value = &rest[..end_idx];
        let trailing = rest[end_idx + quote.len_utf8()..].trim();
        if !trailing.is_empty() && !trailing.starts_with('#') && !trailing.starts_with(';') {
            return Err(format!("unexpected trailing characters '{trailing}'"));
        }
        Ok(value)
    } else {
        let without_comment = match trimmed.find(['#', ';']) {
            Some(idx) => &trimmed[..idx],
            None => trimmed,
        };
        Ok(without_comment.trim())
    }
}

fn parse_device_list(raw: &str) -> Result<Vec<String>, String> {
    if raw.trim().is_empty() {
        return Err("device list must not be empty".to_string());
    }

    let mut devices = Vec::new();
    for part in raw.split(',') {
        let path = part.trim();
        if path.is_empty() {
            return Err(format!("invalid device list '{raw}': empty entry"));
        }
        if !devices.iter().any(|existing| existing == path) {
            devices.push(path.to_string());
        }
    }

    Ok(devices)
}

fn extend_unique(target: &mut Vec<String>, items: Vec<String>) {
    for item in items {
        if !target.iter().any(|existing| existing == &item) {
            target.push(item);
        }
    }
}

fn parse_mode(value: &str) -> Result<Mode, String> {
    match value.to_ascii_lowercase().as_str() {
        "input" => Ok(Mode::Input),
        "als" => Ok(Mode::Als),
        "both" => Ok(Mode::Both),
        _ => Err(format!(
            "invalid mode '{value}': expected 'input', 'als', or 'both'"
        )),
    }
}

fn parse_non_negative_f64(raw: &str, name: &str) -> Result<f64, String> {
    let value: f64 = raw
        .parse()
        .map_err(|_| format!("invalid {name} '{raw}': expected a non-negative number"))?;
    if !value.is_finite() || value < 0.0 {
        return Err(format!("invalid {name} '{raw}': must be finite and >= 0"));
    }
    Ok(value)
}

fn parse_bool(value: &str) -> Result<bool, String> {
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "1" => Ok(true),
        "false" | "no" | "0" => Ok(false),
        _ => Err(format!(
            "invalid boolean '{value}': expected true/false, yes/no, or 1/0"
        )),
    }
}

fn parse_brightness(raw: &str) -> Result<i32, String> {
    let value: i32 = raw
        .parse()
        .map_err(|_| format!("invalid brightness '{raw}': expected a positive integer"))?;
    if value < 1 {
        return Err(format!("invalid brightness '{value}': must be >= 1"));
    }
    Ok(value)
}

fn parse_positive_u64(raw: &str, name: &str) -> Result<u64, String> {
    let value: u64 = raw
        .parse()
        .map_err(|_| format!("invalid {name} '{raw}': expected a positive integer"))?;
    if value < 1 {
        return Err(format!("invalid {name} '{value}': must be >= 1"));
    }
    Ok(value)
}

pub fn parse_config_str(contents: &str, source: &str) -> Result<PartialConfig, String> {
    let mut cfg = PartialConfig::default();

    for (idx, line) in contents.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }

        let Some((raw_key, raw_val)) = trimmed.split_once('=') else {
            return Err(format!("{source}:{line_no}: expected 'key = value'"));
        };

        let key = raw_key.trim();
        let value = parse_value_token(raw_val).map_err(|e| format!("{source}:{line_no}: {e}"))?;

        match key {
            "mode" => {
                cfg.mode = Some(parse_mode(value).map_err(|e| format!("{source}:{line_no}: {e}"))?);
            }
            "device" | "devices" => {
                let parsed =
                    parse_device_list(value).map_err(|e| format!("{source}:{line_no}: {e}"))?;
                let list = cfg.device_files.get_or_insert_with(Vec::new);
                extend_unique(list, parsed);
            }
            "als_device" => {
                if value.is_empty() {
                    return Err(format!(
                        "{source}:{line_no}: 'als_device' must not be empty"
                    ));
                }
                cfg.als_device = Some(value.to_string());
            }
            "als_low" => {
                cfg.als_low = Some(
                    parse_non_negative_f64(value, "als_low")
                        .map_err(|e| format!("{source}:{line_no}: {e}"))?,
                );
            }
            "als_high" => {
                cfg.als_high = Some(
                    parse_non_negative_f64(value, "als_high")
                        .map_err(|e| format!("{source}:{line_no}: {e}"))?,
                );
            }
            "als_hysteresis" => {
                cfg.als_hysteresis = Some(
                    parse_non_negative_f64(value, "als_hysteresis")
                        .map_err(|e| format!("{source}:{line_no}: {e}"))?,
                );
            }
            "brightness" => {
                cfg.brightness =
                    Some(parse_brightness(value).map_err(|e| format!("{source}:{line_no}: {e}"))?);
            }
            "timeout" => {
                cfg.timeout = Some(
                    parse_positive_u64(value, "timeout")
                        .map_err(|e| format!("{source}:{line_no}: {e}"))?,
                );
            }
            "dim_timeout" => {
                cfg.dim_timeout = Some(
                    parse_positive_u64(value, "dim_timeout")
                        .map_err(|e| format!("{source}:{line_no}: {e}"))?,
                );
            }
            "dim" => {
                cfg.dim = Some(parse_bool(value).map_err(|e| format!("{source}:{line_no}: {e}"))?);
            }
            "lazy" => {
                cfg.lazy = Some(parse_bool(value).map_err(|e| format!("{source}:{line_no}: {e}"))?);
            }
            _ => {
                return Err(format!("{source}:{line_no}: unknown option '{key}'"));
            }
        }
    }

    Ok(cfg)
}

pub fn load_config_file(path: &Path, required: bool) -> Result<PartialConfig, String> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            debug!("Loaded config file: {}", path.display());
            parse_config_str(&contents, &path.display().to_string())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound && !required => {
            debug!("Default config file not found: {}", path.display());
            Ok(PartialConfig::default())
        }
        Err(e) => Err(format!(
            "Failed to read config file '{}': {e}",
            path.display()
        )),
    }
}

pub fn parse_args_from<I, S>(program: &str, args: I) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    parse_args_with_default_config(program, args, Path::new(DEFAULT_CONFIG_PATH))
}

pub fn parse_args_with_default_config<I, S>(
    program: &str,
    args: I,
    default_config_path: &Path,
) -> Result<CliAction, String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    let opts = build_options();
    let matches = opts.parse(args).map_err(|e| e.to_string())?;

    if matches.opt_present("h") {
        let brief = format!("Usage: {program} [options]");
        return Ok(CliAction::Help(opts.usage(&brief)));
    }

    if matches.opt_present("v") {
        return Ok(CliAction::Version);
    }

    if matches.opt_present("test") {
        return Ok(CliAction::Test);
    }

    if matches.opt_present("test-events") {
        return Ok(CliAction::TestEvents);
    }

    if !matches.free.is_empty() {
        return Err(format!(
            "Unexpected positional argument(s): {}",
            matches.free.join(", ")
        ));
    }

    let (config_path, config_required) = match matches.opt_str("c") {
        Some(path) => (PathBuf::from(path), true),
        None => (default_config_path.to_path_buf(), false),
    };

    let file_cfg = load_config_file(&config_path, config_required)?;

    let mode = matches
        .opt_str("m")
        .map(|raw| parse_mode(&raw))
        .transpose()?;

    let raw_devices = matches.opt_strs("d");
    let device_files = if raw_devices.is_empty() {
        None
    } else {
        let mut parsed = Vec::new();
        for raw in raw_devices {
            extend_unique(&mut parsed, parse_device_list(&raw)?);
        }
        Some(parsed)
    };

    let als_device = match matches.opt_str("a") {
        Some(raw) if raw.trim().is_empty() => {
            return Err("Invalid als-device: must not be empty".to_string());
        }
        Some(raw) => Some(raw.trim().to_string()),
        None => None,
    };

    let als_low = matches
        .opt_str("als-low")
        .map(|raw| parse_non_negative_f64(&raw, "als-low"))
        .transpose()?;

    let als_high = matches
        .opt_str("als-high")
        .map(|raw| parse_non_negative_f64(&raw, "als-high"))
        .transpose()?;

    let als_hysteresis = matches
        .opt_str("als-hysteresis")
        .map(|raw| parse_non_negative_f64(&raw, "als-hysteresis"))
        .transpose()?;

    let brightness = matches
        .opt_str("b")
        .map(|raw| parse_brightness(&raw))
        .transpose()?;

    let timeout = matches
        .opt_str("t")
        .map(|raw| parse_positive_u64(&raw, "timeout"))
        .transpose()?;

    let dim_timeout = matches
        .opt_str("dim-timeout")
        .map(|raw| parse_positive_u64(&raw, "dim-timeout"))
        .transpose()?;

    let cli_cfg = PartialConfig {
        mode,
        device_files,
        als_device,
        als_low,
        als_high,
        als_hysteresis,
        brightness,
        timeout,
        dim_timeout,
        dim: matches.opt_present("n").then_some(false),
        lazy: matches.opt_present("l").then_some(true),
    };

    Ok(CliAction::Run(Config::from_layers(file_cfg, cli_cfg)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn nonexistent_default() -> PathBuf {
        PathBuf::from("/nonexistent/tp-auto-kbbl-test.conf")
    }

    fn write_temp_config(name: &str, contents: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "tp-auto-kbbl-{name}-{}-{nanos}.conf",
            std::process::id()
        ));
        fs::write(&path, contents).unwrap();
        path
    }

    #[test]
    fn parse_args_defaults() {
        let action = parse_args_with_default_config(
            "tp-auto-kbbl",
            std::iter::empty::<&str>(),
            &nonexistent_default(),
        )
        .unwrap();
        assert_eq!(
            action,
            CliAction::Run(Config {
                mode: Mode::Input,
                device_files: vec!["auto".to_string()],
                als_device: "auto".to_string(),
                als_low: 20.0,
                als_high: 80.0,
                als_hysteresis: 5.0,
                brightness: 2,
                timeout: 15,
                dim_timeout: None,
                dim: true,
                lazy: false,
            })
        );
    }

    #[test]
    fn parse_args_short_and_long_flags() {
        let short = parse_args_with_default_config(
            "tp-auto-kbbl",
            [
                "-m",
                "both",
                "-n",
                "-l",
                "-d",
                "/dev/input/event5",
                "-a",
                "/sys/bus/iio/devices/iio:device2/",
                "-b",
                "1",
                "-t",
                "30",
            ],
            &nonexistent_default(),
        )
        .unwrap();
        assert_eq!(
            short,
            CliAction::Run(Config {
                mode: Mode::Both,
                device_files: vec!["/dev/input/event5".to_string()],
                als_device: "/sys/bus/iio/devices/iio:device2/".to_string(),
                als_low: 20.0,
                als_high: 80.0,
                als_hysteresis: 5.0,
                brightness: 1,
                timeout: 30,
                dim_timeout: None,
                dim: false,
                lazy: true,
            })
        );

        let long = parse_args_with_default_config(
            "tp-auto-kbbl",
            [
                "--mode",
                "als",
                "--no-dim",
                "--lazy",
                "--device",
                "/dev/input/event0",
                "--als-device",
                "/sys/bus/iio/devices/iio:device5/",
                "--als-low",
                "15.5",
                "--als-high",
                "120",
                "--als-hysteresis",
                "3.5",
                "--brightness",
                "3",
                "--timeout",
                "60",
                "--dim-timeout",
                "20",
            ],
            &nonexistent_default(),
        )
        .unwrap();
        assert_eq!(
            long,
            CliAction::Run(Config {
                mode: Mode::Als,
                device_files: vec!["/dev/input/event0".to_string()],
                als_device: "/sys/bus/iio/devices/iio:device5/".to_string(),
                als_low: 15.5,
                als_high: 120.0,
                als_hysteresis: 3.5,
                brightness: 3,
                timeout: 60,
                dim_timeout: Some(20),
                dim: false,
                lazy: true,
            })
        );
    }

    #[test]
    fn parse_args_multiple_devices_repeated_and_comma_separated() {
        let action = parse_args_with_default_config(
            "tp-auto-kbbl",
            [
                "-d",
                "/dev/input/event3,/dev/input/event5",
                "--device",
                "/dev/input/event6",
                "-d",
                "/dev/input/event5",
            ],
            &nonexistent_default(),
        )
        .unwrap();
        assert_eq!(
            action,
            CliAction::Run(Config {
                mode: Mode::Input,
                device_files: vec![
                    "/dev/input/event3".to_string(),
                    "/dev/input/event5".to_string(),
                    "/dev/input/event6".to_string(),
                ],
                als_device: "auto".to_string(),
                als_low: 20.0,
                als_high: 80.0,
                als_hysteresis: 5.0,
                brightness: 2,
                timeout: 15,
                dim_timeout: None,
                dim: true,
                lazy: false,
            })
        );
    }

    #[test]
    fn parse_args_help_and_version() {
        match parse_args_with_default_config("tp-auto-kbbl", ["-h"], &nonexistent_default())
            .unwrap()
        {
            CliAction::Help(usage) => {
                assert!(usage.contains("Usage: tp-auto-kbbl [options]"));
                assert!(usage.contains("--config"));
                assert!(usage.contains("--mode"));
                assert!(usage.contains("--als-device"));
                assert!(usage.contains("--dim-timeout"));
            }
            other => panic!("expected Help, got {other:?}"),
        }
        assert_eq!(
            parse_args_with_default_config("tp-auto-kbbl", ["--version"], &nonexistent_default())
                .unwrap(),
            CliAction::Version
        );
        assert_eq!(
            parse_args_with_default_config("tp-auto-kbbl", ["--test"], &nonexistent_default())
                .unwrap(),
            CliAction::Test
        );
        assert_eq!(
            parse_args_with_default_config(
                "tp-auto-kbbl",
                ["--test-events"],
                &nonexistent_default()
            )
            .unwrap(),
            CliAction::TestEvents
        );
    }

    #[test]
    fn parse_args_rejects_invalid_inputs() {
        let def = nonexistent_default();
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-m", "invalid"], &def).is_err());
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-a", ""], &def).is_err());
        assert!(
            parse_args_with_default_config(
                "tp-auto-kbbl",
                ["--als-low", "80", "--als-high", "80"],
                &def
            )
            .is_err()
        );
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["--als-low", "-1"], &def).is_err());
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["--als-hysteresis", "-2"], &def)
                .is_err()
        );
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-b", "0"], &def).is_err());
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-b", "-1"], &def).is_err());
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-b", "abc"], &def).is_err());
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-t", "0"], &def).is_err());
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-t", "nope"], &def).is_err());
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["--dim-timeout", "0"], &def).is_err()
        );
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["--dim-timeout", "nope"], &def)
                .is_err()
        );
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["--dim-timeout", "15"], &def).is_err()
        );
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["--dim-timeout", "20"], &def).is_err()
        );
        assert!(
            parse_args_with_default_config(
                "tp-auto-kbbl",
                ["-t", "10", "--dim-timeout", "10"],
                &def
            )
            .is_err()
        );
        assert!(
            parse_args_with_default_config(
                "tp-auto-kbbl",
                ["-t", "10", "--dim-timeout", "12"],
                &def
            )
            .is_err()
        );
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["-d", ""], &def).is_err());
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["-d", "/dev/input/event3,"], &def)
                .is_err()
        );
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["--unknown"], &def).is_err());
        assert!(parse_args_with_default_config("tp-auto-kbbl", ["extra"], &def).is_err());
    }

    #[test]
    fn parse_config_str_handles_comments_quotes_booleans_and_als() {
        let raw = r#"
            # Full config example
            ; Another comment style
            mode = als
            device = "/dev/input/by-path/kbd#0" # inline comment
            als_device = /sys/bus/iio/devices/iio:device2/
            als_low = 10
            als_high = 60.5
            als_hysteresis = 2.5
            brightness = 1 ; dim max
            timeout = 45
            dim_timeout = 15
            dim = no
            lazy = Yes
        "#;

        let parsed = parse_config_str(raw, "test.conf").unwrap();
        assert_eq!(
            parsed,
            PartialConfig {
                mode: Some(Mode::Als),
                device_files: Some(vec!["/dev/input/by-path/kbd#0".to_string()]),
                als_device: Some("/sys/bus/iio/devices/iio:device2/".to_string()),
                als_low: Some(10.0),
                als_high: Some(60.5),
                als_hysteresis: Some(2.5),
                brightness: Some(1),
                timeout: Some(45),
                dim_timeout: Some(15),
                dim: Some(false),
                lazy: Some(true),
            }
        );
    }

    #[test]
    fn parse_config_str_handles_multiple_devices() {
        let comma = "devices = /dev/input/event3, /dev/input/event5 # kbd + touchpad\n";
        let parsed_comma = parse_config_str(comma, "test.conf").unwrap();
        assert_eq!(
            parsed_comma.device_files,
            Some(vec![
                "/dev/input/event3".to_string(),
                "/dev/input/event5".to_string(),
            ])
        );

        let repeated = "\
            device = /dev/input/event3\n\
            device = /dev/input/event5\n\
            device = /dev/input/event3\n";
        let parsed_repeated = parse_config_str(repeated, "test.conf").unwrap();
        assert_eq!(
            parsed_repeated.device_files,
            Some(vec![
                "/dev/input/event3".to_string(),
                "/dev/input/event5".to_string(),
            ])
        );
    }

    #[test]
    fn parse_config_str_rejects_bad_lines_with_line_numbers() {
        let err = parse_config_str("timeout 10", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("\nunknown = 1", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:2"), "unexpected error: {err}");

        let err = parse_config_str("mode = magic", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("als_device = \"\"", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("als_low = -5", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("brightness = 0", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("timeout = 0", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("dim_timeout = 0", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("dim_timeout = nope", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("dim = maybe", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("device = \"/dev/input/event3", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("device = \"\"", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");

        let err = parse_config_str("devices = /dev/input/event3, ", "test.conf").unwrap_err();
        assert!(err.contains("test.conf:1"), "unexpected error: {err}");
    }

    #[test]
    fn default_config_file_is_loaded_and_cli_overrides_it() {
        let path = write_temp_config(
            "precedence",
            "mode = both\ndevices = /dev/input/event9, /dev/input/event10\nals_device = /sys/bus/iio/devices/iio:device2\nals_low = 15\nals_high = 90\nbrightness = 1\ntimeout = 40\ndim_timeout = 10\ndim = false\nlazy = true\n",
        );

        let from_file =
            parse_args_with_default_config("tp-auto-kbbl", std::iter::empty::<&str>(), &path)
                .unwrap();
        assert_eq!(
            from_file,
            CliAction::Run(Config {
                mode: Mode::Both,
                device_files: vec![
                    "/dev/input/event9".to_string(),
                    "/dev/input/event10".to_string(),
                ],
                als_device: "/sys/bus/iio/devices/iio:device2".to_string(),
                als_low: 15.0,
                als_high: 90.0,
                als_hysteresis: 5.0,
                brightness: 1,
                timeout: 40,
                dim_timeout: Some(10),
                dim: false,
                lazy: true,
            })
        );

        let overridden = parse_args_with_default_config(
            "tp-auto-kbbl",
            [
                "-m",
                "als",
                "-d",
                "/dev/input/event1",
                "-b",
                "2",
                "--timeout",
                "20",
                "--dim-timeout",
                "5",
            ],
            &path,
        )
        .unwrap();
        assert_eq!(
            overridden,
            CliAction::Run(Config {
                mode: Mode::Als,
                device_files: vec!["/dev/input/event1".to_string()],
                als_device: "/sys/bus/iio/devices/iio:device2".to_string(),
                als_low: 15.0,
                als_high: 90.0,
                als_hysteresis: 5.0,
                brightness: 2,
                timeout: 20,
                dim_timeout: Some(5),
                dim: false,
                lazy: true,
            })
        );

        // File dim_timeout (10) >= CLI timeout (10) must be rejected
        assert!(
            parse_args_with_default_config("tp-auto-kbbl", ["--timeout", "10"], &path).is_err()
        );

        let _ = fs::remove_file(&path);
    }

    #[test]
    fn explicit_config_flag_loads_file_and_errors_if_missing() {
        let path = write_temp_config("explicit", "timeout = 25\n");
        let path_str = path.to_str().unwrap();

        let action = parse_args_with_default_config(
            "tp-auto-kbbl",
            ["-c", path_str],
            &nonexistent_default(),
        )
        .unwrap();
        assert_eq!(
            action,
            CliAction::Run(Config {
                mode: Mode::Input,
                device_files: vec!["auto".to_string()],
                als_device: "auto".to_string(),
                als_low: 20.0,
                als_high: 80.0,
                als_hysteresis: 5.0,
                brightness: 2,
                timeout: 25,
                dim_timeout: None,
                dim: true,
                lazy: false,
            })
        );

        let _ = fs::remove_file(&path);

        let missing = parse_args_with_default_config(
            "tp-auto-kbbl",
            ["--config", "/nonexistent/custom.conf"],
            &nonexistent_default(),
        );
        assert!(missing.is_err());
    }

    #[test]
    fn bundled_default_conf_parses_to_defaults() {
        let contents = include_str!("../tp-auto-kbbl.conf");
        let parsed = parse_config_str(contents, "tp-auto-kbbl.conf").unwrap();
        let cfg = Config::from_layers(parsed, PartialConfig::default()).unwrap();
        assert_eq!(
            cfg,
            Config {
                mode: DEFAULT_MODE,
                device_files: vec![DEFAULT_DEVICE.to_string()],
                als_device: DEFAULT_ALS_DEVICE.to_string(),
                als_low: DEFAULT_ALS_LOW,
                als_high: DEFAULT_ALS_HIGH,
                als_hysteresis: DEFAULT_ALS_HYSTERESIS,
                brightness: DEFAULT_BRIGHTNESS,
                timeout: DEFAULT_TIMEOUT_SECS,
                dim_timeout: None,
                dim: DEFAULT_DIM,
                lazy: DEFAULT_LAZY,
            }
        );
    }
}
