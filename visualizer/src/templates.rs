//! HTML page assembly. Each public render function returns a full
//! `text/html` document built by concatenating static assets we embed
//! at compile time (`include_str!`).

const N64_BODY_PATH: &str = include_str!("static/n64_body_path.txt");
const THEME_INIT_JS: &str = include_str!("static/theme_init.js");
const BASE_CSS:      &str = include_str!("static/base.css");

const INDEX_PAGE_CSS:  &str = include_str!("static/index.css");
const INDEX_PAGE_BODY: &str = include_str!("static/index_body.html");
const INDEX_PAGE_JS:   &str = include_str!("static/index.js");

const PLAYER_PAGE_CSS:  &str = include_str!("static/player.css");
const PLAYER_PAGE_BODY: &str = include_str!("static/player_body.html");
const PLAYER_PAGE_JS:   &str = include_str!("static/player.js");

const SHARED_JS_BODY: &str = include_str!("static/shared.js");

fn shared_js() -> String {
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
