//! The files of a crate for its program: `files!()`.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use std::path::{Path, PathBuf};
use syn::{Error, Result};

/// The directories with files that are needed while the program runs.
const DIRS: [&str; 6] = ["app/views", "app/assets", "app/javascript", "vendor/assets", "vendor/javascript", "config/locales"];
const IMPORT_MAP: &str = "config/importmap.toml";

pub fn expand() -> Result<TokenStream> {
    let Some(root) = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        return Err(Error::new(Span::call_site(), "files! needs to know the directory of the crate, which Cargo tells"));
    };
    let mut files = Vec::new();
    for dir in DIRS {
        list(&root.join(dir), dir, &mut files);
    }
    if root.join(IMPORT_MAP).is_file() {
        files.extend(root.join(IMPORT_MAP).to_str().map(|path| (IMPORT_MAP.to_string(), path.to_string())));
    }
    files.sort();
    let (names, paths): (Vec<_>, Vec<_>) = files.into_iter().unzip();
    Ok(quote! {{
        #[cfg(debug_assertions)]
        const FILES: ::noolara::app::Files = ::noolara::app::Files::in_dir(::core::env!("CARGO_MANIFEST_DIR"));
        #[cfg(not(debug_assertions))]
        const FILES: ::noolara::app::Files = ::noolara::app::Files::embedded(&[#((#names, ::core::include_bytes!(#paths))),*]);
        FILES
    }})
}

/// All files in a directory and those in it, with their names from the root of the crate.
fn list(dir: &Path, name: &str, files: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let (Ok(own), Some(place)) = (entry.file_name().into_string(), path.to_str()) else { continue };
        // Such as `.keep`, and what editors leave behind.
        if own.starts_with('.') || own.ends_with('~') {
            continue;
        }
        let name = format!("{name}/{own}");
        if path.is_dir() { list(&path, &name, files) } else { files.push((name, place.to_string())) }
    }
}
