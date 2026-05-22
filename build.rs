// Tell the macOS linker to stamp the cdylib's LC_ID_DYLIB with a bare
// filename instead of cargo's absolute build-tree path. Mupen64Plus
// then resolves the plugin via the standard dyld search rules (matching
// how upstream `mupen64plus-input-sdl` is built) regardless of where
// the .dylib actually lives on disk.
//
// Linux ELF doesn't have an equivalent foot-gun, so the flag is a
// macOS-only no-op elsewhere.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rustc-cdylib-link-arg=-Wl,-install_name,mupen64plus-input-zmq.dylib");
    }
}
