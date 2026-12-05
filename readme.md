# ⌨️💡 tp-auto-kbbl

## ThinkPad Auto Keyboard Backlight

`tp-auto-kbbl` enables keyboard backlighting whenever you interact with your laptop (typing on the keyboard, or optionally moving/tapping the touchpad, TrackPoint, or mouse). After activity ends (+ timeout), the backlight turns off automatically. It runs in the background on your Linux laptop and monitors one or more input event devices (default `/dev/input/event3`).

It should work on any ThinkPad (tested on a T470s and X1 Carbon Gen 9) and probably other laptops as well.
Let me know if it runs on your device.

To keep CPU/RAM usage low and portability high, I've used [Rust](https://www.rust-lang.org/) for development.
This is my first project with it, so if spot anything weird – or plain wrong – let me know! I'm thankful for any advice.

## Warning

`tp-auto-kbbl` works similar to a keylogger (requires root to capture keyboard events system-wide). Always be sure to check the source code.

## Usage

```
Usage: tp-auto-kbbl [options]

Options:
    -h, --help          prints this help message
    -v, --version       prints the version
    -c, --config FILE   path to config file (default: /etc/tp-auto-kbbl.conf)
    -m, --mode MODE     trigger mode: input, als, or both (default: input)
    -n, --no-dim        don't dim before bg turns off
    -l, --lazy          don't check actual hw brightness state
    -d, --device DEVICE input device file(s) to monitor (repeatable or comma-separated)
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
```

For verbose debug logging, set `RUST_LOG=debug` in the environment.

### Trigger modes & Ambient Light Sensor (ALS)

You can choose how `tp-auto-kbbl` decides when and how brightly to turn on the backlight via `-m` / `--mode` (or `mode = ...` in `/etc/tp-auto-kbbl.conf`):

- **`input`** *(default)*: Only monitors input devices (keyboard, touchpad, TrackPoint, mouse).
- **`als`**: Only reads the Linux IIO ambient light sensor (no `/dev/input/event*` devices are opened).
- **`both`**: Wakes the backlight on input activity and turns it off after `timeout`, while using the ambient light sensor to pick the target brightness (staying off in bright rooms, dimmed in medium light, and full brightness in the dark).

With `als_device = auto` (the default), `tp-auto-kbbl` scans `/sys/bus/iio/devices/iio:device*` for an illuminance attribute (`in_illuminance_input`, `in_illuminance_raw`, etc., applying `*_scale` and `*_offset` automatically). You can also pass an explicit IIO device directory or sysfs file:

```bash
# Ambient light sensor only (e.g. ThinkPad X1 Yoga Gen 3 / S1 Yoga)
tp-auto-kbbl --mode als --als-device /sys/bus/iio/devices/iio:device2/

# Combine keyboard activity with auto-detected ambient light sensor
sudo tp-auto-kbbl --mode both --als-device auto --als-low 20 --als-high 80
```

You can find your IIO ambient light sensor with `ls /sys/bus/iio/devices/*/in_illuminance*`.

### Finding the right input device

The default configuration (`/dev/input/event3`) works out of the box on many ThinkPads. However, depending on your laptop model — or if you use keyboard remapping software like `keymapper`, `keyd`, `kanata`, or `interception-tools` (which grabs the physical keyboard and creates a virtual keyboard device) — your keyboard may be on a different event number.

To find the right `eventX` device (for your keyboard, virtual keyboard, touchpad, or TrackPoint), run:

```bash
cat /proc/bus/input/devices
```

Look for the matching `N: Name=` block and check its `H: Handlers=` line for `eventX`, for example:

```text
N: Name="AT Translated Set 2 keyboard"
H: Handlers=sysrq kbd leds event3
```

Then configure `/dev/input/eventX` in `/etc/tp-auto-kbbl.conf` (or pass it with `-d`). If event numbers change across reboots, you can also check `ls -l /dev/input/by-path/` for a stable symlink.

### Monitoring multiple devices (e.g. keyboard + touchpad)

You can monitor multiple input devices (keyboard, touchpad, TrackPoint, mouse) at the same time by repeating `-d`/`--device` or passing a comma-separated list:

```bash
sudo tp-auto-kbbl -d /dev/input/event3 -d /dev/input/event5
# or
sudo tp-auto-kbbl -d /dev/input/event3,/dev/input/event5
```

### Configuration file

By default, `tp-auto-kbbl` reads `/etc/tp-auto-kbbl.conf` if it exists (or a custom path passed via `-c` / `--config`). Any command-line flags override values from the config file.

```ini
# /etc/tp-auto-kbbl.conf
mode = input
# Use `device` or `devices` with a comma-separated list or repeated lines
devices = /dev/input/event3, /dev/input/event5
als_device = auto
als_low = 20
als_high = 80
als_hysteresis = 5
brightness = 2
timeout = 15
dim = true
lazy = false
```

## Installation

Download the latest [release](https://github.com/saibotd/tp-auto-kbbl/releases), or clone and build it yourself with `cargo build --release` (pure Rust, no C `-dev` libraries required).

### Copy the binary

    sudo cp tp-auto-kbbl /usr/bin/

### Try it out

```
tp-auto-kbbl

# You'll probably get an error like this
Error: Failed to open input device '/dev/input/event3': Permission denied (os error 13)

# Once more as root
sudo tp-auto-kbbl

Monitoring input device: /dev/input/event3
  Input device ID: bus 0x11 vendor 0x1 product 0x1 version 0xab83
  Input device name: "AT Translated Set 2 keyboard"
  Phys location: isa0060/serio0/input0
Setting brightness to 0
```

Your backlight should turn off immediately. Try if it turns on when you press any button.
If not, check which event device to use via `cat /proc/bus/input/devices` and set it in `/etc/tp-auto-kbbl.conf` or via `-d`.

### Systemd service

```
# Copy the config file and unit file
sudo cp tp-auto-kbbl.conf /etc/tp-auto-kbbl.conf
sudo cp tp-auto-kbbl.service /etc/systemd/system/

# (optional) Adjust settings in /etc/tp-auto-kbbl.conf
sudo nano /etc/tp-auto-kbbl.conf

# Reload daemons
sudo systemctl daemon-reload

# Start the service
sudo systemctl start tp-auto-kbbl

# Check if the service runs fine
sudo systemctl status tp-auto-kbbl

Mär 04 14:02:06 Huffer systemd[1]: Started Auto toggle keyboard back-lighting.
Mär 04 14:02:06 Huffer tp-auto-kbbl[343]: Input device ID: bus 0x11 vendor 0x1 p
Mär 04 14:02:06 Huffer tp-auto-kbbl[343]: Evdev version: 10001
Mär 04 14:02:06 Huffer tp-auto-kbbl[343]: Input device name: "AT Translated Set
Mär 04 14:02:06 Huffer tp-auto-kbbl[343]: Phys location: isa0060/serio0/input0
Mär 04 14:02:07 Huffer tp-auto-kbbl[343]: Setting brightness to 0
Mär 04 14:02:09 Huffer tp-auto-kbbl[343]: Setting brightness to 2
Mär 04 14:02:25 Huffer tp-auto-kbbl[343]: Setting brightness to 0

# Finally enable the service
sudo systemctl enable tp-auto-kbbl

```

Copyright © 2020 Tobias Duehr
