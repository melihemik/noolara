//! A program that is built for production contains the files in these directories. Cargo doesn't know
//! about them, so this tells it where new ones may be.

fn main() {
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var("PROFILE").is_ok_and(|profile| profile == "release") {
        for dir in ["app", "config", "public", "vendor"] {
            // One that isn't there would have everything built again each time.
            if std::path::Path::new(dir).exists() {
                println!("cargo::rerun-if-changed={dir}");
            }
        }
    }
}
