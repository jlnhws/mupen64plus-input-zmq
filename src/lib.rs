//! mupen64plus-input-zmq: ZeroMQ-driven input plugin for Mupen64Plus.
//!
//! In `bind` mode the plugin owns its per-slot SUB sockets directly
//! (clients PUB-connect to it). In `connect` mode (recommended) it
//! connects to a standalone `mupen64-input-zmq-proxy`, which fans
//! out to clients, gates an admin override path, runs the glitch
//! system, and re-publishes every forwarded message on a capture
//! port tagged `ctrl.<N>`.

use std::ffi::CString;
use std::os::raw::{c_char, c_int, c_void};
use std::sync::OnceLock;

mod config;
mod m64p_ffi;
mod recv;
pub mod state;
use m64p_ffi::*;

const PLUGIN_NAME:             &str  = "Mupen64Plus ZeroMQ Input Plugin";
const PLUGIN_VERSION:           c_int = 0x000500; // 0.5.0
const INPUT_PLUGIN_API_VERSION: c_int = 0x020100;

static PLUGIN_NAME_C: OnceLock<CString> = OnceLock::new();

struct DebugCtx {
    callback: Option<DebugCallback>,
    context:  *mut c_void,
}

// Mupen calls into us only on the emulator thread for these entry points;
// the debug callback itself is reentrant. Sharing a *mut c_void context is
// safe because we never dereference it — we hand it back to the callback.
unsafe impl Send for DebugCtx {}
unsafe impl Sync for DebugCtx {}

static DEBUG: OnceLock<DebugCtx> = OnceLock::new();

/// Core lib handle, captured at `PluginStartup` and consumed at
/// `InitiateControllers` to dlsym the Config API.
struct CoreHandle(m64p_dynlib_handle);
unsafe impl Send for CoreHandle {}
unsafe impl Sync for CoreHandle {}
static CORE_LIB: OnceLock<CoreHandle> = OnceLock::new();

fn debug_log(level: m64p_msg_level, msg: &str) {
    let Some(d) = DEBUG.get() else { return };
    let Some(cb) = d.callback else { return };
    if let Ok(c) = CString::new(msg) {
        cb(d.context, level as c_int, c.as_ptr());
    }
}

pub(crate) fn log_info(msg: &str)  { debug_log(m64p_msg_level::M64MSG_INFO, msg); }
pub(crate) fn log_warn(msg: &str)  { debug_log(m64p_msg_level::M64MSG_WARNING, msg); }
pub(crate) fn log_error(msg: &str) { debug_log(m64p_msg_level::M64MSG_ERROR, msg); }

// ---- Plugin lifecycle --------------------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn PluginStartup(
    core_lib: m64p_dynlib_handle,
    context: *mut c_void,
    debug_callback: Option<DebugCallback>,
) -> c_int {
    let _ = DEBUG.set(DebugCtx { callback: debug_callback, context });
    let _ = CORE_LIB.set(CoreHandle(core_lib));
    log_info("mupen64plus-input-zmq 0.5.0 starting up");
    // NOTE: config is intentionally NOT read here. mupen64plus applies
    // --set CLI overrides AFTER PluginStartup, so reading config now
    // would miss them. We defer to InitiateControllers, matching how
    // the upstream input-sdl / input-bot plugins do it.
    m64p_error::M64ERR_SUCCESS as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn PluginShutdown() -> c_int {
    recv::stop();
    log_info("mupen64plus-input-zmq shutting down");
    m64p_error::M64ERR_SUCCESS as c_int
}

#[unsafe(no_mangle)]
pub extern "C" fn PluginGetVersion(
    plugin_type:     *mut m64p_plugin_type,
    plugin_version:  *mut c_int,
    api_version:     *mut c_int,
    plugin_name_ptr: *mut *const c_char,
    capabilities:    *mut c_int,
) -> c_int {
    unsafe {
        if !plugin_type.is_null() {
            *plugin_type = m64p_plugin_type::M64PLUGIN_INPUT;
        }
        if !plugin_version.is_null() {
            *plugin_version = PLUGIN_VERSION;
        }
        if !api_version.is_null() {
            *api_version = INPUT_PLUGIN_API_VERSION;
        }
        if !plugin_name_ptr.is_null() {
            let name = PLUGIN_NAME_C.get_or_init(|| CString::new(PLUGIN_NAME).unwrap());
            *plugin_name_ptr = name.as_ptr();
        }
        if !capabilities.is_null() {
            *capabilities = 0;
        }
    }
    m64p_error::M64ERR_SUCCESS as c_int
}

// ---- Input plugin entry points -----------------------------------------

#[unsafe(no_mangle)]
pub extern "C" fn InitiateControllers(control_info: CONTROL_INFO) {
    // First-call initialization: config is now finalized (mupen64plus has
    // applied --set CLI overrides), so this is the right point to read
    // it and bring the recv thread up.
    let core_lib = CORE_LIB.get().map(|h| h.0).unwrap_or(std::ptr::null_mut());
    config::load(core_lib);
    let cfg = config::get();
    log_info(&format!(
        "config: mode={} timeout={}ms axis_max=±{} plugged=[{},{},{},{}]",
        cfg.mode.as_str(),
        cfg.disconnect_timeout_ms,
        cfg.axis_max,
        cfg.plugged[0] as u8, cfg.plugged[1] as u8,
        cfg.plugged[2] as u8, cfg.plugged[3] as u8,
    ));
    recv::start();

    if control_info.Controls.is_null() {
        return;
    }
    unsafe {
        for i in 0..state::NUM_CONTROLLERS {
            let c = control_info.Controls.add(i);
            (*c).Present = cfg.plugged[i] as c_int;
            (*c).RawData = 0;
            (*c).Plugin  = PLUGIN_NONE;
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn ControllerCommand(_control: c_int, _command: *mut u8) {}

#[unsafe(no_mangle)]
pub extern "C" fn ReadController(_control: c_int, _command: *mut u8) {}

#[unsafe(no_mangle)]
pub extern "C" fn RomOpen() -> c_int {
    1
}

#[unsafe(no_mangle)]
pub extern "C" fn RomClosed() {}

// `BUTTONS` from m64p_plugin.h is `union { unsigned int Value; struct { ... } }`,
// so writing the packed `u32` through the pointer is layout-equivalent to
// writing the Value field of the union. Hot path: one relaxed atomic load,
// one u32 store. No allocation, no syscall, no lock.
#[unsafe(no_mangle)]
pub extern "C" fn GetKeys(control: c_int, keys: *mut u32) {
    if keys.is_null() {
        return;
    }
    let idx = control as usize;
    let value = state::load(idx);
    unsafe {
        *keys = value;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn SDL_KeyDown(_keymod: c_int, _keysym: c_int) {}

#[unsafe(no_mangle)]
pub extern "C" fn SDL_KeyUp(_keymod: c_int, _keysym: c_int) {}
