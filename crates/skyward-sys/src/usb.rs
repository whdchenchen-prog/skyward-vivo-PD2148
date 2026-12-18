//! The functions the USB port offers, which init sets up as
//! `sys.usb.config` asks: adb while the recovery waits, with files over MTP
//! beside it while file transfer is on.

use crate::{prop, set_prop, wait_prop};
use anyhow::{Result, anyhow, ensure};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static MTP: AtomicBool = AtomicBool::new(false);

/// What the port offers while nothing else has it.
pub fn resting() -> &'static str {
    if MTP.load(Ordering::Relaxed) {
        "mtp,adb"
    } else {
        "adb"
    }
}

/// Whether MTP goes beside adb while the port rests: from when its function
/// has its descriptors until it goes.
pub fn set_mtp(on: bool) {
    MTP.store(on, Ordering::Relaxed);
}

/// Ask init for `config` and wait until it is in place. Going to "none"
/// also waits for adbd to be gone, so its function is free.
pub fn set(config: &str, timeout: Duration) -> Result<()> {
    set_prop("sys.usb.config", config)?;
    wait_prop("sys.usb.state", config, timeout)?;
    if config == "none" {
        let start = Instant::now();
        while !matches!(prop("init.svc.adbd").as_deref(), None | Some("stopped")) {
            ensure!(
                start.elapsed() < timeout,
                "adbd still runs {} ms after the port went to none",
                timeout.as_millis()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    Ok(())
}

/// Hand the port to `config` through "none", which stops the programs
/// serving it and takes every function off; init then sets the port up
/// once the programs behind the new configuration are ready.
pub fn switch(config: &str, timeout: Duration) -> Result<()> {
    set("none", timeout)?;
    match set(config, timeout) {
        Ok(()) => Ok(()),
        Err(e) => {
            // A function that did not come up must not leave the port with
            // none: adb is what the recovery can always serve.
            match start_adb(timeout) {
                Ok(()) => {
                    let _ = crate::kmsg(&format!("the port went back to adb after {config} was not taken"));
                }
                Err(back) => {
                    let _ = crate::kmsg(&format!("the port did not go back to adb after {config} was not taken: {back:#}"));
                }
            }
            Err(e)
        }
    }
}

/// Whether the port is configured with adb in the functions it offers.
pub fn adb_configured() -> bool {
    prop("sys.usb.state")
        .unwrap_or_default()
        .split(',')
        .any(|function| function == "adb")
}

/// Whether the port is serving adb, not merely named as such: init runs
/// adbd and adbd has opened its function. A configuration that stopped
/// after naming adb leaves the state behind with nothing behind it. The
/// port may rest as `mtp,adb`, which serves adb just as `adb` does.
pub fn adb_ready() -> bool {
    let ffs = prop("sys.usb.ffs.ready");
    adb_configured()
        && prop("init.svc.adbd").as_deref() == Some("running")
        && (ffs.as_deref() == Some("1") || ffs.is_none())
}

/// Bring adb up, taking the port through "none" first when it is not
/// serving adb. The first step is best effort: adb is what is wanted, and
/// asking for it with the function free matters more than init answering
/// the step before in time.
pub fn start_adb(timeout: Duration) -> Result<()> {
    if adb_ready() {
        return Ok(());
    }
    // An adbd already on its way is given a moment to open its function
    // before the port is taken from it.
    if prop("init.svc.adbd").as_deref() == Some("running") {
        let _ = wait_prop(
            "sys.usb.ffs.ready",
            "1",
            timeout.min(Duration::from_secs(1)),
        );
        if adb_ready() {
            return Ok(());
        }
    }
    // The controller init names from the bootloader is what the port is
    // bound to; an init that did not run its own rule would leave it unset.
    if prop("sys.usb.controller").is_none()
        && let Some(controller) = prop("ro.boot.usbcontroller")
    {
        let _ = set_prop("sys.usb.controller", controller.as_str());
    }
    // The state may name adb while nothing behind it runs; going through
    // "none" is what starts adbd and binds the function afresh.
    let _ = set("none", timeout);
    if set("adb", timeout).is_ok() {
        return Ok(());
    }
    // The property actions may not have run: taking the port through
    // "none" took the function's link and state off, and nothing has put
    // them back. Ask init for adbd itself.
    let _ = set_prop("ctl.start", "adbd");
    let _ = wait_prop("sys.usb.ffs.ready", "1", timeout);
    if adb_ready() {
        return Ok(());
    }
    Err(anyhow!(
        "adbd is {:?}, ffs ready {:?}, usb state {:?}, controller {:?}",
        prop("init.svc.adbd"),
        prop("sys.usb.ffs.ready"),
        prop("sys.usb.state"),
        prop("sys.usb.controller")
    ))
}
