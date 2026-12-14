//! HTML page assembly. Each public render function returns a full
//! `text/html` document built by concatenating the static assets we
//! embed at compile time (`include_str!`). The shared head/body/script
//! layout matches the Python `_wrap()` exactly so the JS expectations
//! (CSS class names, element IDs, WebSocket URLs) stay identical.

const N64_BODY_PATH: &str = include_str!("static/n64_body_path.txt");
const THEME_INIT_JS:  &str = include_str!("static/theme_init.js");
const BASE_CSS:       &str = include_str!("static/base.css");

const INDEX_PAGE_CSS:  &str = include_str!("static/index.css");
const INDEX_PAGE_BODY: &str = include_str!("static/index_body.html");
const INDEX_PAGE_JS:   &str = include_str!("static/index.js");

const PLAYER_PAGE_CSS:  &str = include_str!("static/player.css");
const PLAYER_PAGE_BODY: &str = include_str!("static/player_body.html");
const PLAYER_PAGE_JS:   &str = include_str!("static/player.js");

const ADMIN_INDEX_CSS:  &str = include_str!("static/admin_index.css");
const ADMIN_INDEX_BODY: &str = include_str!("static/admin_index_body.html");
const ADMIN_INDEX_JS:   &str = include_str!("static/admin_index.js");

const ADMIN_PLAYER_CSS:  &str = include_str!("static/admin_player.css");
const ADMIN_PLAYER_BODY: &str = include_str!("static/admin_player_body.html");
const ADMIN_PLAYER_JS:   &str = include_str!("static/admin_player.js");

const ADMIN_PORTS_CSS:  &str = include_str!("static/admin_ports.css");
const ADMIN_PORTS_BODY: &str = include_str!("static/admin_ports_body.html");
const ADMIN_PORTS_JS:   &str = include_str!("static/admin_ports.js");

const SHARED_JS_BODY: &str = include_str!("static/shared.js");
/// Keyboard keymap + the /ws/admin client, shared by both override pages.
const ADMIN_KEYS_JS:  &str = include_str!("static/admin_keys.js");

/// SHARED_JS in Python prepends `const N64_BODY_PATH = ...;` to the
/// hand-written script. We do the same at render time so the JS file
/// on disk stays a clean script you can lint.
fn shared_js() -> String {
    // The path is a long single line with no embedded quotes or
    // newlines, so JSON-ifying it is just wrapping in quotes.
    let path = N64_BODY_PATH.trim();
    format!("const N64_BODY_PATH = \"{path}\";\n{SHARED_JS_BODY}")
}

fn wrap(title: &str, page_css: &str, body: &str, page_js: &str) -> String {
    let shared = shared_js();
    format!(
        "<!DOCTYPE html>\n\
         <html lang=\"en\">\n<head>\n\
         <meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title}</title>\n\
         <script>{THEME_INIT_JS}</script>\n\
         <style>\n{BASE_CSS}{page_css}\n</style>\n\
         </head>\n<body>\n\
         {body}\
         <script>\n{shared}{page_js}\n</script>\n\
         </body>\n</html>\n"
    )
}

pub fn index_html() -> String {
    wrap(
        "mupen64plus-input-zmq visualizer",
        INDEX_PAGE_CSS,
        INDEX_PAGE_BODY,
        INDEX_PAGE_JS,
    )
}

pub fn player_html() -> String {
    wrap(
        "mupen64plus-input-zmq — player",
        PLAYER_PAGE_CSS,
        PLAYER_PAGE_BODY,
        PLAYER_PAGE_JS,
    )
}

pub fn admin_index_html() -> String {
    wrap(
        "Admin — mupen64plus-input-zmq",
        ADMIN_INDEX_CSS,
        ADMIN_INDEX_BODY,
        &format!("{ADMIN_KEYS_JS}\n{ADMIN_INDEX_JS}"),
    )
}

pub fn admin_player_html() -> String {
    wrap(
        "Admin player — mupen64plus-input-zmq",
        ADMIN_PLAYER_CSS,
        ADMIN_PLAYER_BODY,
        &format!("{ADMIN_KEYS_JS}\n{ADMIN_PLAYER_JS}"),
    )
}

pub fn admin_ports_html() -> String {
    wrap(
        "Ports — mupen64plus-input-zmq",
        ADMIN_PORTS_CSS,
        ADMIN_PORTS_BODY,
        ADMIN_PORTS_JS,
    )
}
