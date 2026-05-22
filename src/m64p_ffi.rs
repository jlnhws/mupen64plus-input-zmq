//! Hand-written FFI types for the Mupen64Plus plugin API.
//!
//! Mirrors the subset of `m64p_types.h` and `m64p_plugin.h` needed by an
//! input plugin. We deliberately avoid bindgen — the plugin API is small
//! and stable, and a hand-written translation keeps the build dependency-
//! free and the FFI surface explicit.

#![allow(non_snake_case, non_camel_case_types, dead_code)]

use std::os::raw::{c_char, c_int, c_void};

pub type m64p_dynlib_handle = *mut c_void;

#[repr(C)]
#[derive(Clone, Copy)]
pub enum m64p_error {
    M64ERR_SUCCESS         = 0,
    M64ERR_NOT_INIT        = 1,
    M64ERR_ALREADY_INIT    = 2,
    M64ERR_INCOMPATIBLE    = 3,
    M64ERR_INPUT_ASSERT    = 4,
    M64ERR_INPUT_INVALID   = 5,
    M64ERR_INPUT_NOT_FOUND = 6,
    M64ERR_NO_MEMORY       = 7,
    M64ERR_FILES           = 8,
    M64ERR_INTERNAL        = 9,
    M64ERR_INVALID_STATE   = 10,
    M64ERR_PLUGIN_FAIL     = 11,
    M64ERR_SYSTEM_FAIL     = 12,
    M64ERR_UNSUPPORTED     = 13,
    M64ERR_WRONG_TYPE      = 14,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub enum m64p_msg_level {
    M64MSG_ERROR   = 1,
    M64MSG_WARNING = 2,
    M64MSG_INFO    = 3,
    M64MSG_STATUS  = 4,
    M64MSG_VERBOSE = 5,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub enum m64p_plugin_type {
    M64PLUGIN_NULL  = 0,
    M64PLUGIN_RSP   = 1,
    M64PLUGIN_GFX   = 2,
    M64PLUGIN_AUDIO = 3,
    M64PLUGIN_INPUT = 4,
    M64PLUGIN_CORE  = 5,
}

pub const PLUGIN_NONE: c_int = 1;

#[repr(C)]
pub struct CONTROL {
    pub Present: c_int,
    pub RawData: c_int,
    pub Plugin:  c_int,
    pub Type:    c_int,
}

#[repr(C)]
pub struct CONTROL_INFO {
    pub Controls: *mut CONTROL,
}

pub type DebugCallback = extern "C" fn(*mut c_void, c_int, *const c_char);

// ----- Config API ------------------------------------------------------
// Subset of m64p_config.h sufficient to read/write the [Input-ZMQ]
// section. We resolve these pointers via dlsym on the core lib handle
// passed to PluginStartup; mupen64plus's own osal layer does the same
// thing.

pub type m64p_handle = *mut c_void;

pub type ptr_ConfigOpenSection =
    unsafe extern "C" fn(SectionName: *const c_char, ConfigSectionHandle: *mut m64p_handle) -> c_int;

pub type ptr_ConfigSetDefaultInt = unsafe extern "C" fn(
    m64p_handle,
    *const c_char,
    c_int,
    *const c_char,
) -> c_int;

pub type ptr_ConfigSetDefaultString = unsafe extern "C" fn(
    m64p_handle,
    *const c_char,
    *const c_char,
    *const c_char,
) -> c_int;

pub type ptr_ConfigGetParamInt = unsafe extern "C" fn(m64p_handle, *const c_char) -> c_int;

// Returns a pointer to mupen's internal string storage. Caller must
// copy out before any other config call invalidates it.
pub type ptr_ConfigGetParamString =
    unsafe extern "C" fn(m64p_handle, *const c_char) -> *const c_char;

unsafe extern "C" {
    pub fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
