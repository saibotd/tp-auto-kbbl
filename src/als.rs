use std::fs;
use std::path::{Path, PathBuf};

const IIO_DEVICES_DIR: &str = "/sys/bus/iio/devices";

/// Abstraction over an ambient light sensor for testability.
pub trait AmbientLightSensor {
    fn read_illuminance(&self) -> Result<f64, String>;
}

#[derive(Debug, Clone)]
pub struct IioLightSensor {
    value_path: PathBuf,
    scale_path: Option<PathBuf>,
    offset_path: Option<PathBuf>,
}

impl IioLightSensor {
    pub fn open(spec: &str) -> Result<Self, String> {
        Self::open_with_iio_root(spec, Path::new(IIO_DEVICES_DIR))
    }

    pub fn open_with_iio_root(spec: &str, iio_root: &Path) -> Result<Self, String> {
        if spec.eq_ignore_ascii_case("auto") {
            return Self::auto_discover(iio_root);
        }

        let path = Path::new(spec);
        if path.is_dir() {
            Self::from_device_dir(path)
        } else if path.is_file() {
            Ok(Self::from_value_file(path))
        } else {
            Err(format!("Ambient light sensor path '{spec}' does not exist"))
        }
    }

    pub fn path(&self) -> &Path {
        &self.value_path
    }

    pub fn discover_all() -> Vec<Self> {
        Self::discover_all_in(Path::new(IIO_DEVICES_DIR))
    }

    pub fn discover_all_in(iio_root: &Path) -> Vec<Self> {
        let Ok(entries) = fs::read_dir(iio_root) else {
            return Vec::new();
        };

        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with("iio:device"))
            })
            .collect();
        dirs.sort();

        dirs.into_iter()
            .filter_map(|dir| Self::from_device_dir(&dir).ok())
            .collect()
    }

    fn auto_discover(iio_root: &Path) -> Result<Self, String> {
        let entries = fs::read_dir(iio_root).map_err(|e| {
            format!(
                "Failed to scan IIO devices in '{}': {e} (specify an explicit path with --als-device / als_device)",
                iio_root.display()
            )
        })?;

        let mut dirs: Vec<PathBuf> = entries
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| name.starts_with("iio:device"))
            })
            .collect();
        dirs.sort();

        for dir in dirs {
            if let Ok(sensor) = Self::from_device_dir(&dir) {
                return Ok(sensor);
            }
        }

        Err(format!(
            "No IIO ambient light sensor found under '{}' (specify an explicit path with --als-device / als_device)",
            iio_root.display()
        ))
    }

    fn from_device_dir(dir: &Path) -> Result<Self, String> {
        let candidates = [
            ("in_illuminance_input", None, None),
            (
                "in_illuminance_raw",
                Some("in_illuminance_scale"),
                Some("in_illuminance_offset"),
            ),
            ("in_illuminance0_input", None, None),
            (
                "in_illuminance0_raw",
                Some("in_illuminance0_scale"),
                Some("in_illuminance0_offset"),
            ),
        ];

        for (value_name, scale_name, offset_name) in candidates {
            let value_path = dir.join(value_name);
            if value_path.is_file() {
                let scale_path = scale_name.map(|n| dir.join(n)).filter(|p| p.is_file());
                let offset_path = offset_name.map(|n| dir.join(n)).filter(|p| p.is_file());
                return Ok(Self {
                    value_path,
                    scale_path,
                    offset_path,
                });
            }
        }

        Err(format!(
            "No illuminance attribute found in '{}' (expected in_illuminance_input or in_illuminance_raw)",
            dir.display()
        ))
    }

    fn from_value_file(path: &Path) -> Self {
        let mut scale_path = None;
        let mut offset_path = None;

        if let (Some(parent), Some(file_name)) =
            (path.parent(), path.file_name().and_then(|n| n.to_str()))
            && let Some(prefix) = file_name.strip_suffix("_raw")
        {
            let scale = parent.join(format!("{prefix}_scale"));
            if scale.is_file() {
                scale_path = Some(scale);
            }
            let offset = parent.join(format!("{prefix}_offset"));
            if offset.is_file() {
                offset_path = Some(offset);
            }
        }

        Self {
            value_path: path.to_path_buf(),
            scale_path,
            offset_path,
        }
    }
}

fn read_sysfs_f64(path: &Path) -> Result<f64, String> {
    let raw = fs::read_to_string(path)
        .map_err(|e| format!("Failed to read '{}': {e}", path.display()))?;
    raw.trim().parse::<f64>().map_err(|_| {
        format!(
            "Invalid numeric value '{}' in '{}'",
            raw.trim(),
            path.display()
        )
    })
}

impl AmbientLightSensor for IioLightSensor {
    fn read_illuminance(&self) -> Result<f64, String> {
        let value = read_sysfs_f64(&self.value_path)?;
        let offset = match &self.offset_path {
            Some(path) => read_sysfs_f64(path)?,
            None => 0.0,
        };
        let scale = match &self.scale_path {
            Some(path) => read_sysfs_f64(path)?,
            None => 1.0,
        };
        Ok(((value + offset) * scale).max(0.0))
    }
}

/// Maps an ambient illuminance reading (in lux or raw sensor units) to a desired
/// keyboard backlight level in `0..=target_brightness`, applying hysteresis around
/// thresholds to avoid rapid flickering.
pub fn map_illuminance_to_brightness(
    lux: f64,
    previous_level: Option<i32>,
    target_brightness: i32,
    low_threshold: f64,
    high_threshold: f64,
    hysteresis: f64,
) -> i32 {
    if target_brightness <= 0 {
        return 0;
    }

    if target_brightness == 1 {
        let h = hysteresis.clamp(0.0, high_threshold * 0.5);
        return match previous_level {
            None => i32::from(lux < high_threshold),
            Some(0) => i32::from(lux < high_threshold - h),
            Some(_) => i32::from(lux < high_threshold + h),
        };
    }

    let h = hysteresis.clamp(0.0, (high_threshold - low_threshold) * 0.5);

    match previous_level {
        None => {
            if lux >= high_threshold {
                0
            } else if lux >= low_threshold {
                1
            } else {
                target_brightness
            }
        }
        Some(0) => {
            if lux < low_threshold - h {
                target_brightness
            } else if lux < high_threshold - h {
                1
            } else {
                0
            }
        }
        Some(1) => {
            if lux >= high_threshold + h {
                0
            } else if lux < low_threshold - h {
                target_brightness
            } else {
                1
            }
        }
        Some(_) => {
            if lux >= high_threshold + h {
                0
            } else if lux >= low_threshold + h {
                1
            } else {
                target_brightness
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "tp-auto-kbbl-als-{name}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn reads_illuminance_raw_with_scale_and_offset() {
        let dir = make_temp_dir("raw");
        fs::write(dir.join("in_illuminance_raw"), "100\n").unwrap();
        fs::write(dir.join("in_illuminance_scale"), "0.5\n").unwrap();
        fs::write(dir.join("in_illuminance_offset"), "10\n").unwrap();

        let sensor = IioLightSensor::open(dir.to_str().unwrap()).unwrap();
        let lux = sensor.read_illuminance().unwrap();
        assert!((lux - 55.0).abs() < 1e-6);

        // Also works when given the raw file path directly
        let raw_file = dir.join("in_illuminance_raw");
        let direct = IioLightSensor::open(raw_file.to_str().unwrap()).unwrap();
        assert!((direct.read_illuminance().unwrap() - 55.0).abs() < 1e-6);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prefers_in_illuminance_input_and_auto_discovers() {
        let root = make_temp_dir("auto");
        let accel = root.join("iio:device0");
        let als = root.join("iio:device2");
        fs::create_dir_all(&accel).unwrap();
        fs::create_dir_all(&als).unwrap();

        fs::write(accel.join("in_accel_x_raw"), "123\n").unwrap();
        fs::write(als.join("in_illuminance_input"), "42.5\n").unwrap();
        fs::write(als.join("in_illuminance_raw"), "999\n").unwrap();

        let sensor = IioLightSensor::open_with_iio_root("auto", &root).unwrap();
        assert_eq!(sensor.path(), als.join("in_illuminance_input"));
        assert!((sensor.read_illuminance().unwrap() - 42.5).abs() < 1e-6);

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn auto_discover_errors_when_no_light_sensor_present() {
        let root = make_temp_dir("empty");
        fs::create_dir_all(root.join("iio:device0")).unwrap();

        let err = IioLightSensor::open_with_iio_root("auto", &root).unwrap_err();
        assert!(err.contains("No IIO ambient light sensor found"));

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn maps_illuminance_with_hysteresis() {
        // Initial mapping (no prior level)
        assert_eq!(
            map_illuminance_to_brightness(10.0, None, 2, 20.0, 80.0, 5.0),
            2
        );
        assert_eq!(
            map_illuminance_to_brightness(50.0, None, 2, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(90.0, None, 2, 20.0, 80.0, 5.0),
            0
        );

        // From level 2: holds until >= 25.0
        assert_eq!(
            map_illuminance_to_brightness(24.9, Some(2), 2, 20.0, 80.0, 5.0),
            2
        );
        assert_eq!(
            map_illuminance_to_brightness(25.0, Some(2), 2, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(85.0, Some(2), 2, 20.0, 80.0, 5.0),
            0
        );

        // From level 1: holds between 15.0 and < 85.0
        assert_eq!(
            map_illuminance_to_brightness(15.0, Some(1), 2, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(14.9, Some(1), 2, 20.0, 80.0, 5.0),
            2
        );
        assert_eq!(
            map_illuminance_to_brightness(84.9, Some(1), 2, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(85.0, Some(1), 2, 20.0, 80.0, 5.0),
            0
        );

        // From level 0: holds until < 75.0
        assert_eq!(
            map_illuminance_to_brightness(75.0, Some(0), 2, 20.0, 80.0, 5.0),
            0
        );
        assert_eq!(
            map_illuminance_to_brightness(74.9, Some(0), 2, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(14.9, Some(0), 2, 20.0, 80.0, 5.0),
            2
        );
    }

    #[test]
    fn maps_illuminance_with_zero_hysteresis_without_boundary_oscillation() {
        assert_eq!(
            map_illuminance_to_brightness(20.0, Some(2), 2, 20.0, 80.0, 0.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(20.0, Some(1), 2, 20.0, 80.0, 0.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(80.0, Some(1), 2, 20.0, 80.0, 0.0),
            0
        );
        assert_eq!(
            map_illuminance_to_brightness(80.0, Some(0), 2, 20.0, 80.0, 0.0),
            0
        );
    }

    #[test]
    fn maps_illuminance_when_target_brightness_is_one() {
        assert_eq!(
            map_illuminance_to_brightness(50.0, None, 1, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(80.0, None, 1, 20.0, 80.0, 5.0),
            0
        );
        assert_eq!(
            map_illuminance_to_brightness(76.0, Some(0), 1, 20.0, 80.0, 5.0),
            0
        );
        assert_eq!(
            map_illuminance_to_brightness(74.0, Some(0), 1, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(84.0, Some(1), 1, 20.0, 80.0, 5.0),
            1
        );
        assert_eq!(
            map_illuminance_to_brightness(85.0, Some(1), 1, 20.0, 80.0, 5.0),
            0
        );
    }
}
