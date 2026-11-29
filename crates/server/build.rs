use std::path::PathBuf;

fn main() {
    check_web_dist();
}

fn check_web_dist() {
    let manifest_dir =
        PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let web_dist = manifest_dir.join("../../web/dist");
    println!("cargo:rerun-if-changed=../../web/dist");

    let required = [
        "index.html",
        "app.css",
        "app.js",
        "manifest.webmanifest",
        "icon.svg",
    ];
    for file in required {
        println!("cargo:rerun-if-changed=../../web/dist/{file}");
    }

    if required.iter().any(|file| !web_dist.join(file).is_file()) {
        println!(
            "cargo::error=Web assets missing at web/dist. Run: cd web && npm ci && npm run build"
        );
    }
}
