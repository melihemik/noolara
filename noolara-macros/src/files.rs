//! The files of a crate for its program: `files!()` and `run!(application)`.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use std::path::{Path, PathBuf};
use syn::{Error, Expr, Result};

/// The directories with files that are needed while the program runs, and how the names of these
/// files end.
const OF_ALL: [(&str, &str); 6] = [
    ("app/views", ""),
    ("app/assets", ""),
    ("app/javascript", ""),
    ("vendor/assets", ""),
    ("vendor/javascript", ""),
    ("config/locales", ""),
];

/// What only applications have. The keys for the credentials are next to them, and must never get
/// into a program.
const OF_APPLICATIONS: [(&str, &str); 3] = [("public", ""), ("config/environments", ".toml"), ("config/credentials", ".toml.enc")];

const IMPORT_MAP: &str = "config/importmap.toml";
const SETTINGS: [&str; 2] = ["config/settings.toml", "config/credentials.toml.enc"];

/// The name of a file from the root of the crate, and where it is.
type File = (String, String);

pub fn expand(input: TokenStream) -> Result<TokenStream> {
    match input.is_empty() {
        true => Ok(embed(&of_engine(&root()?))),
        false => Err(Error::new_spanned(input, "files!() takes no arguments")),
    }
}

pub fn run(input: TokenStream) -> Result<TokenStream> {
    if input.is_empty() {
        return Err(Error::new(Span::call_site(), "run! wants to know what makes the application: noolara::run!(blog::application)"));
    }
    let application: Expr = syn::parse2(input)?;
    let files = embed(&of_application(&root()?));
    Ok(quote!(::noolara::cli::main_with(#files, #application)))
}

fn root() -> Result<PathBuf> {
    let root = std::env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from);
    root.ok_or_else(|| Error::new(Span::call_site(), "this needs to know the directory of the crate, which Cargo tells"))
}

fn embed(files: &[File]) -> TokenStream {
    let (names, paths): (Vec<_>, Vec<_>) = files.iter().map(|(name, path)| (name, path)).unzip();
    quote! {{
        #[cfg(debug_assertions)]
        const FILES: ::noolara::app::Files = ::noolara::app::Files::in_dir(::core::env!("CARGO_MANIFEST_DIR"));
        #[cfg(not(debug_assertions))]
        const FILES: ::noolara::app::Files = ::noolara::app::Files::embedded(&[#((#names, ::core::include_bytes!(#paths))),*]);
        FILES
    }}
}

fn of_engine(root: &Path) -> Vec<File> {
    collect(root, &OF_ALL, &[IMPORT_MAP])
}

fn of_application(root: &Path) -> Vec<File> {
    let mut files = of_engine(root);
    files.extend(collect(root, &OF_APPLICATIONS, &SETTINGS));
    files
}

fn collect(root: &Path, dirs: &[(&str, &str)], single: &[&str]) -> Vec<File> {
    let mut files = Vec::new();
    for (dir, end) in dirs {
        list(&root.join(dir), dir, end, &mut files);
    }
    let single = single.iter().map(|name| (name, root.join(name))).filter(|(_, path)| path.is_file());
    files.extend(single.filter_map(|(name, path)| Some((name.to_string(), path.to_str()?.to_string()))));
    files.sort();
    files
}

/// All files in a directory and those in it whose names end like this.
fn list(dir: &Path, name: &str, end: &str, files: &mut Vec<File>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let (Ok(own), Some(place)) = (entry.file_name().into_string(), path.to_str()) else { continue };
        // Such as `.keep`, and what editors leave behind. Others look for `/.well-known/security.txt`.
        if own.starts_with('.') && own != ".well-known" || own.ends_with('~') {
            continue;
        }
        let name = format!("{name}/{own}");
        if path.is_dir() {
            list(&path, &name, end, files);
        } else if own.ends_with(end) {
            files.push((name, place.to_string()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_in_a_program() {
        let dir = tempfile::tempdir().unwrap();
        let of_engine = ["app/views/posts/index.html", "config/importmap.toml", "config/locales/en.yml", "vendor/javascript/chart.js"];
        let of_application = [
            "config/credentials.toml.enc",
            "config/credentials/production.toml.enc",
            "config/environments/production.toml",
            "config/settings.toml",
            "public/.well-known/security.txt",
            "public/robots.txt",
        ];
        let others = [
            ".env",
            "app/models/post.rb",
            "app/views/.keep",
            "app/views/posts/index.html~",
            "config/credentials/production.key",
            "config/environments/production.toml.orig",
            "config/master.key",
            "public/.htpasswd",
            "src/main.rs",
        ];
        for name in of_engine.iter().chain(&of_application).chain(&others) {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, name).unwrap();
        }
        let names = |files: Vec<File>| {
            files.iter().for_each(|(name, path)| assert_eq!(std::fs::read_to_string(path).unwrap(), *name));
            files.into_iter().map(|(name, _)| name).collect::<Vec<_>>()
        };
        assert_eq!(names(super::of_engine(dir.path())), of_engine);
        assert_eq!(names(super::of_application(dir.path())), [&of_engine[..], &of_application[..]].concat());
        assert!(super::of_application(&dir.path().join("src")).is_empty());
    }

    #[test]
    fn arguments() {
        let error = |tokens: Result<TokenStream>| tokens.unwrap_err().to_string();
        assert_eq!(error(expand(quote!("app"))), "files!() takes no arguments");
        assert!(error(run(quote!())).contains("noolara::run!(blog::application)"));
        assert!(run(quote!(a, b)).is_err());
        assert!(run(quote!(blog::application)).unwrap().to_string().ends_with(", blog :: application)"));
    }
}
