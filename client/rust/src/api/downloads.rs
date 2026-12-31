//! How songs are kept on this device.

use super::app::app;
use flutter_rust_bridge::frb;

/// Whether songs may also be downloaded over connections that count data.
#[frb(sync)]
pub fn mobile_downloads() -> bool {
    app().mobile_downloads()
}

#[frb(sync)]
pub fn set_mobile_downloads(on: bool) {
    app().set_mobile_downloads(on);
}

/// Whether downloads are left that wait for a connection that does not count data.
#[frb(sync)]
pub fn downloads_wait() -> bool {
    app().downloads_wait()
}
