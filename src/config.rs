//! Reads the `[Input-ZMQ]` section from mupen64plus's config (PLAN.md §6).
//!
//! Resolves the ConfigGet/ConfigSetDefault function pointers by dlsym'ing
//! the core library handle that's passed to `PluginStartup`. The
//! original C bot plugin does the same dance via mupen64plus's osal
//! layer; we just call dlsym directly to avoid the indirection.
//!
//! All values are read once at plugin startup and cached in a
//! `OnceLock<Config>` for the recv thread to consult.

use std::ffi::{CStr, CString};
use std::os::raw::{c_int, c_void};
use std::sync::OnceLock;

use crate::m64p_ffi::*;

const NUM: usize = 4;
const SECTION: &str = "Input-ZMQ";
const M64ERR_SUCCESS: c_int = 0;

/// Whether the plugin's per-slot SUB sockets bind their endpoints
/// (clients PUB-connect directly to the plugin) or connect to a
/// proxy that owns them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode { Bind, Connect }

impl Mode {
    fn from_config_str(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "connect" => Mode::Connect,
            _         => Mode::Bind,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Bind    => "bind",
            Mode::Connect => "connect",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Config {
    pub endpoints:             [String; NUM],
    pub plugged:               [bool; NUM],
    pub disconnect_timeout_ms: u32,
    pub axis_max:              i8,
    pub mode:                  Mode,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            endpoints: [
                "ipc:///tmp/mupen64-input-0.sock".into(),
                "ipc:///tmp/mupen64-input-1.sock".into(),
                "ipc:///tmp/mupen64-input-2.sock".into(),
                "ipc:///tmp/mupen64-input-3.sock".into(),
            ],
            plugged:               [true, true, true, true],
            disconnect_timeout_ms: 250,
            axis_max:              80,
            mode:                  Mode::Bind,
        }
    }
}

static CONFIG: OnceLock<Config> = OnceLock::new();

pub fn get() -> &'static Config {
    CONFIG.get_or_init(Config::default)
}

/// Resolve config function pointers from the core lib, open `[Input-ZMQ]`,
/// register defaults, and read the resulting values into the cache.
/// Falls back to defaults silently if any step fails — we'd rather run
/// with sensible defaults than refuse to load.
pub fn load(core_lib: m64p_dynlib_handle) {
    let cfg = match read_from_core(core_lib) {
        Ok(cfg) => cfg,
        Err(why) => {
            crate::log_warn(&format!(
                "config load failed ({why}); using defaults"
            ));
            Config::default()
        }
    };
    let _ = CONFIG.set(cfg);
}

fn read_from_core(core_lib: m64p_dynlib_handle) -> Result<Config, String> {
    if core_lib.is_null() {
        return Err("core lib handle is null".into());
    }
    let funcs = ConfigFuncs::load(core_lib)?;

    let mut handle: m64p_handle = std::ptr::null_mut();
    let section = CString::new(SECTION).unwrap();
    let rc = unsafe { (funcs.open_section)(section.as_ptr(), &mut handle) };
    if rc != M64ERR_SUCCESS {
        return Err(format!("ConfigOpenSection({SECTION}) returned {rc}"));
    }

    let defaults = Config::default();

    // Register defaults so the values appear in mupen64plus.cfg on first
    // run. Existing user values are preserved.
    for i in 0..NUM {
        let name = CString::new(format!("endpoint_{i}")).unwrap();
        let val = CString::new(defaults.endpoints[i].clone()).unwrap();
        let help = CString::new(format!(
            "ZMQ endpoint to bind for slot {i}. URL form (ipc:// or tcp://)."
        ))
        .unwrap();
        unsafe { (funcs.set_default_string)(handle, name.as_ptr(), val.as_ptr(), help.as_ptr()) };

        let name = CString::new(format!("plugged_{i}")).unwrap();
        let help = CString::new(format!(
            "Whether slot {i} is reported as plugged in (1) or absent (0)."
        ))
        .unwrap();
        unsafe {
            (funcs.set_default_int)(
                handle,
                name.as_ptr(),
                defaults.plugged[i] as c_int,
                help.as_ptr(),
            )
        };
    }

    let timeout_help =
        CString::new("Reset slot to neutral after this many ms with no message (0 to disable).")
            .unwrap();
    let timeout_name = CString::new("disconnect_timeout_ms").unwrap();
    unsafe {
        (funcs.set_default_int)(
            handle,
            timeout_name.as_ptr(),
            defaults.disconnect_timeout_ms as c_int,
            timeout_help.as_ptr(),
        )
    };

    let axis_max_help =
        CString::new("Clamp incoming stick X/Y to ±this value before packing.").unwrap();
    let axis_max_name = CString::new("axis_max").unwrap();
    unsafe {
        (funcs.set_default_int)(
            handle,
            axis_max_name.as_ptr(),
            defaults.axis_max as c_int,
            axis_max_help.as_ptr(),
        )
    };

    let mode_help = CString::new(
        "Socket mode: 'bind' (default; clients PUB-connect to the plugin) or \
         'connect' (plugin SUB-connects to a standalone proxy's XPUB endpoints).",
    ).unwrap();
    let mode_name = CString::new("mode").unwrap();
    let mode_default = CString::new(defaults.mode.as_str()).unwrap();
    unsafe {
        (funcs.set_default_string)(
            handle,
            mode_name.as_ptr(),
            mode_default.as_ptr(),
            mode_help.as_ptr(),
        )
    };

    // Read back the (now-guaranteed-present) values.
    let mut endpoints = defaults.endpoints.clone();
    let mut plugged = defaults.plugged;

    for i in 0..NUM {
        let name = CString::new(format!("endpoint_{i}")).unwrap();
        let p = unsafe { (funcs.get_string)(handle, name.as_ptr()) };
        if !p.is_null() {
            if let Ok(s) = unsafe { CStr::from_ptr(p) }.to_str() {
                endpoints[i] = s.to_owned();
            }
        }

        let name = CString::new(format!("plugged_{i}")).unwrap();
        let v = unsafe { (funcs.get_int)(handle, name.as_ptr()) };
        plugged[i] = v != 0;
    }

    let timeout_ms = unsafe { (funcs.get_int)(handle, timeout_name.as_ptr()) }
        .max(0) as u32;
    let axis_max =
        (unsafe { (funcs.get_int)(handle, axis_max_name.as_ptr()) }.clamp(0, 127)) as i8;

    let mode = {
        let p = unsafe { (funcs.get_string)(handle, mode_name.as_ptr()) };
        if p.is_null() {
            defaults.mode
        } else {
            unsafe { CStr::from_ptr(p) }
                .to_str()
                .map(Mode::from_config_str)
                .unwrap_or(defaults.mode)
        }
    };

    Ok(Config {
        endpoints,
        plugged,
        disconnect_timeout_ms: timeout_ms,
        axis_max,
        mode,
    })
}

struct ConfigFuncs {
    open_section:       ptr_ConfigOpenSection,
    set_default_int:    ptr_ConfigSetDefaultInt,
    set_default_string: ptr_ConfigSetDefaultString,
    get_int:            ptr_ConfigGetParamInt,
    get_string:         ptr_ConfigGetParamString,
}

impl ConfigFuncs {
    fn load(core_lib: m64p_dynlib_handle) -> Result<Self, String> {
        unsafe fn sym<T: Copy>(core_lib: *mut c_void, name: &str) -> Result<T, String> {
            let c = CString::new(name).unwrap();
            let p = unsafe { dlsym(core_lib, c.as_ptr()) };
            if p.is_null() {
                return Err(format!("dlsym({name}) returned null"));
            }
            assert_eq!(std::mem::size_of::<T>(), std::mem::size_of::<*mut c_void>());
            Ok(unsafe { std::mem::transmute_copy::<*mut c_void, T>(&p) })
        }
        unsafe {
            Ok(Self {
                open_section:       sym(core_lib, "ConfigOpenSection")?,
                set_default_int:    sym(core_lib, "ConfigSetDefaultInt")?,
                set_default_string: sym(core_lib, "ConfigSetDefaultString")?,
                get_int:            sym(core_lib, "ConfigGetParamInt")?,
                get_string:         sym(core_lib, "ConfigGetParamString")?,
            })
        }
    }
}
