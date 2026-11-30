//! Points the embedded web app (`embed-web` feature) at `apps/web/dist`, or
//! at a generated placeholder page when the PWA has not been built, so the
//! server always compiles.

use std::path::PathBuf;

fn main() {
    let manifest = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let dist = std::env::var("WIRESHOCK_WEB_DIST")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("../web/dist"));
    println!("cargo:rerun-if-env-changed=WIRESHOCK_WEB_DIST");
    println!("cargo:rerun-if-changed={}", dist.display());
    println!("cargo:rerun-if-changed={}", dist.join("index.html").display());

    let folder = if dist.join("index.html").is_file() {
        dist.canonicalize().unwrap_or(dist)
    } else {
        let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("web-placeholder");
        std::fs::create_dir_all(&out).expect("create placeholder dir");
        std::fs::write(
            out.join("index.html"),
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>WireShock</title>\
             <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"></head>\
             <body style=\"font-family:system-ui,sans-serif;max-width:40rem;margin:4rem auto;padding:0 1rem\">\
             <h1>WireShock server is running</h1>\
             <p>This binary was built without the web app. Build it with \
             <code>cd apps/web &amp;&amp; trunk build --release</code> and rebuild the server, \
             or start the server with <code>--web-dir /path/to/dist</code>.</p>\
             <p>The API is available under <code>/api</code> (try <a href=\"/api/info\">/api/info</a>).</p>\
             </body></html>",
        )
        .expect("write placeholder");
        println!("cargo:warning=apps/web/dist not found; embedding a placeholder page");
        out
    };
    println!("cargo:rustc-env=WIRESHOCK_WEB_DIST={}", folder.display());
}
