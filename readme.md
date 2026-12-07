# ⌨️💡 tp-auto-kbbl

**ThinkPad Auto Keyboard Backlight** — a lightweight Linux daemon written in pure Rust that automatically turns your laptop's keyboard backlight on when you interact with it, dims it before turning off, and optionally scales brightness using an ambient light sensor.

Should work on any ThinkPad with a UPower-controlled keyboard backlight (tested on T470s, X1 Carbon Gen 9, and AMD ThinkPads) and other Linux laptops exposing `org.freedesktop.UPower.KbdBacklight`.

## Features

- **Automatic keyboard detection** (`device = auto`) — finds your built-in keyboard automatically instead of guessing `/dev/input/eventX`.
- **Multi-device wakeup** — optionally wake the backlight on touchpad, TrackPoint, mouse, or external keyboard activity too.
- **Smooth lighting transitions** — ramps up smoothly on wakeup, dims at half timeout, and turns off after inactivity.
- **Ambient Light Sensor (ALS) support** — read Linux IIO light sensors (`/sys/bus/iio/devices/iio:device*`) with configurable thresholds and hysteresis, either standalone (`mode = als`) or combined with input activity (`mode = both`).
- **Config file & packaging friendly** — reads `/etc/tp-auto-kbbl.conf` by default; CLI flags override config values.
- **Built-in hardware diagnostics** — `--test` inspects UPower backlight, IIO sensors, and all input devices; `--test-events` shows live input activity.
- **Pure Rust, zero C dependencies** — talks directly to Linux `evdev` and D-Bus (`zbus`), with static `musl` and `gnu` releases for `x86_64` and `aarch64`.

> **Security note:** In `input` and `both` modes, `tp-auto-kbbl` reads raw input devices (`/dev/input/event*`), which requires `root` (or membership in the `input` group). It never inspects which specific keys you press — only whether input activity occurred — and you are encouraged to review the small codebase before running it as root.

---

## Installation

### Pre-built release

Download the archive for your architecture from the [Releases](https://github.com/saibotd/tp-auto-kbbl/releases) page (`x86_64` or `aarch64`, `gnu` or static `musl`), extract it, and copy the files:

```bash
tar -xzf tp-auto-kbbl-*.tar.gz
sudo cp tp-auto-kbbl /usr/bin/
sudo cp tp-auto-kbbl.conf /etc/tp-auto-kbbl.conf
sudo cp tp-auto-kbbl.service /etc/systemd/system/
```

### Build from source

Requires a Rust toolchain (`rustc` / `cargo`, no C `-dev` libraries needed):

```bash
git clone https://github.com/saibotd/tp-auto-kbbl.git
cd tp-auto-kbbl
cargo build --release
```

Or build and install/update the binary, default config, and systemd service in one step:

```bash
./update_install.sh
```

---

## Quick Start

### 1. Check your hardware

Run `--test` (no `sudo` required) to check backlight support, ambient light sensors, and all detected input devices:

```bash
tp-auto-kbbl --test
```

It reports UPower backlight capabilities, detected IIO light sensors, every interactive input device (`keyboard`, `touchpad`, `trackpoint`, `mouse`, `virtual`) with its `/dev/input/eventX` and stable `/dev/input/by-path/` symlink, and prints a suggested `/etc/tp-auto-kbbl.conf`.

### 2. Try it interactively

```bash
sudo tp-auto-kbbl
```

Your backlight will turn off on startup, turn on when you type, dim halfway through the timeout, and turn off after inactivity. Set `RUST_LOG=debug` for verbose logging.

### 3. Enable the systemd service

```bash
# Edit settings if desired (optional — defaults work out of the box)
sudo nano /etc/tp-auto-kbbl.conf

# Reload systemd and start the service
sudo systemctl daemon-reload
sudo systemctl enable --now tp-auto-kbbl
sudo systemctl status tp-auto-kbbl
```

---

## Configuration

By default, `tp-auto-kbbl` loads `/etc/tp-auto-kbbl.conf` if present (or another file via `-c` / `--config`). Command-line flags always override config file values.

| Option | CLI Flag | Default | Description |
| --- | --- | --- | --- |
| `mode` | `-m, --mode` | `input` | Trigger mode: `input`, `als`, or `both` |
| `device` / `devices` | `-d, --device` | `auto` | Input device path(s) or `auto` (comma-separated or repeatable) |
| `als_device` | `-a, --als-device` | `auto` | IIO ambient light sensor directory, sysfs file, or `auto` |
| `als_low` | `--als-low` | `20` | Illuminance below which full target `brightness` is used |
| `als_high` | `--als-high` | `80` | Illuminance at or above which the backlight turns off (`0`) |
| `als_hysteresis` | `--als-hysteresis` | `5` | Hysteresis margin around ALS thresholds to prevent flickering |
| `brightness` | `-b, --brightness` | `2` | Target backlight brightness (`>= 1`, clamped to hardware max) |
| `timeout` | `-t, --timeout` | `15` | Seconds of inactivity before turning off (`input` and `both` modes) |
| `dim_timeout` | `--dim-timeout` | `timeout / 2` | Seconds of inactivity before dimming (must be `< timeout`) |
| `dim` | `-n, --no-dim` | `true` | Dim backlight to `1` before turning off |
| `lazy` | `-l, --lazy` | `false` | Skip periodic hardware brightness drift checks (e.g. after standby) |

### Examples

**Built-in keyboard + touchpad wakeup (`/etc/tp-auto-kbbl.conf`):**

```ini
mode = input
devices = /dev/input/by-path/platform-i8042-serio-0-event-kbd, /dev/input/by-path/platform-AMDI0010:01-event-mouse
brightness = 2
timeout = 15
```

**Ambient light sensor only** (does not open any `/dev/input/event*` devices; e.g. ThinkPad X1 Yoga Gen 3 / S1 Yoga):

```ini
mode = als
als_device = /sys/bus/iio/devices/iio:device2/
als_low = 20
als_high = 80
als_hysteresis = 5
```

**Combined input activity + ambient light sensor** (stays off in bright rooms, scales brightness in dim/dark rooms, and still turns off after `timeout`):

```ini
mode = both
device = auto
als_device = auto
als_low = 20
als_high = 80
timeout = 15
```

---

## CLI Reference

```text
Usage: tp-auto-kbbl [options]

Options:
    -h, --help          prints this help message
    -v, --version       prints the version
        --test          check hardware capabilities and list detected input/ALS devices
        --test-events   listen to all detected input devices and print live activity
    -c, --config FILE   path to config file (default: /etc/tp-auto-kbbl.conf)
    -m, --mode MODE     trigger mode: input, als, or both (default: input)
    -n, --no-dim        don't dim before bg turns off
    -l, --lazy          don't check actual hw brightness state
    -d, --device DEVICE input device file(s) or 'auto' (repeatable or comma-separated)
    -a, --als-device PATH
                        ambient light sensor IIO dir/file or 'auto'
        --als-low LUX   illuminance below which max target brightness is used (default: 20)
        --als-high LUX  illuminance at/above which backlight turns off (default: 80)
        --als-hysteresis LUX
                        hysteresis margin around ALS thresholds (default: 5)
    -b, --brightness BRIGHTNESS
                        target keyboard brightness (1-2)
    -t, --timeout TIMEOUT
                        time before the bg light turns off
        --dim-timeout TIMEOUT
                        time before the bg light dims (default: timeout / 2)
```

---

## Troubleshooting & Device Discovery

- **Wrong input device / keyboard remappers (`keymapper`, `keyd`, `kanata`, `interception-tools`):**
  Keyboard remappers often grab the physical keyboard and expose a virtual keyboard on a different `/dev/input/eventX`. Run live event probing to see exactly which device fires when you type or touch the touchpad:
  ```bash
  sudo tp-auto-kbbl --test-events
  ```
  You can also inspect kernel devices directly with `cat /proc/bus/input/devices` (match `N: Name=` with `eventX` in `H: Handlers=`) or use stable symlinks from `ls -l /dev/input/by-path/`.

- **Finding an ambient light sensor:**
  Run `tp-auto-kbbl --test` or `ls /sys/bus/iio/devices/*/in_illuminance*`. You can pass either the device directory (e.g. `/sys/bus/iio/devices/iio:device2/`) or a specific attribute file; `*_scale` and `*_offset` files are applied automatically.

- **Debug logging:**
  Run with `RUST_LOG=debug sudo -E tp-auto-kbbl` to inspect event timestamps, ALS readings, and D-Bus calls.

---

## License

MIT — Copyright © Tobias Dühr
