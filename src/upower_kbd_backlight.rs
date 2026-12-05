use zbus::proxy;

/// Abstraction over the UPower keyboard backlight D-Bus interface.
pub trait Backlight {
    fn get_max_brightness(&self) -> Result<i32, String>;
    fn get_brightness(&self) -> Result<i32, String>;
    fn set_brightness(&self, value: i32) -> Result<(), String>;
}

#[proxy(
    interface = "org.freedesktop.UPower.KbdBacklight",
    default_service = "org.freedesktop.UPower",
    default_path = "/org/freedesktop/UPower/KbdBacklight"
)]
pub trait KbdBacklight {
    #[zbus(name = "GetMaxBrightness")]
    fn get_max_brightness(&self) -> zbus::Result<i32>;

    #[zbus(name = "GetBrightness")]
    fn get_brightness(&self) -> zbus::Result<i32>;

    #[zbus(name = "SetBrightness")]
    fn set_brightness(&self, value: i32) -> zbus::Result<()>;
}

impl Backlight for KbdBacklightProxyBlocking<'_> {
    fn get_max_brightness(&self) -> Result<i32, String> {
        KbdBacklightProxyBlocking::get_max_brightness(self).map_err(|e| e.to_string())
    }

    fn get_brightness(&self) -> Result<i32, String> {
        KbdBacklightProxyBlocking::get_brightness(self).map_err(|e| e.to_string())
    }

    fn set_brightness(&self, value: i32) -> Result<(), String> {
        KbdBacklightProxyBlocking::set_brightness(self, value).map_err(|e| e.to_string())
    }
}
