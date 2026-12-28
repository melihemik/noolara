//! `noolara new engines/shop --engine` in the directory of an application, which gets the engine as
//! well.

use super::files::Files;
use crate::error::Result;
use std::path::{Component, Path, PathBuf};
use toml::{Table, Value};

/// The application that the directory of an engine is in.
pub(super) struct Host {
    pub root: PathBuf,
    /// Where the engine is from there: `engines/shop`.
    path: String,
    /// What its `Cargo.toml` says about noolara.
    noolara: Table,
    /// Cargo takes everything below it that the application depends on for a part of its workspace.
    pub has_workspace: bool,
}

impl Host {
    pub fn around(engine: &Path) -> Option<Host> {
        let engine = without_detours(engine)?;
        let is_application = |dir: &&Path| ["Cargo.toml", "src/routes.rs"].iter().all(|file| dir.join(file).is_file());
        let root = engine.ancestors().skip(1).find(is_application)?;
        let noolara = match manifest_in(root)?.get("dependencies")?.get("noolara")? {
            Value::Table(noolara) => noolara.clone(),
            version => Table::from_iter([("version".to_string(), version.clone())]),
        };
        let path = engine.strip_prefix(root).ok()?.to_string_lossy().replace('\\', "/");
        let has_workspace = root.ancestors().filter_map(manifest_in).any(|manifest| manifest.contains_key("workspace"));
        Some(Host { root: root.to_path_buf(), path, noolara, has_workspace })
    }

    /// Where its noolara comes from. The engine needs the same one: the types of another one are
    /// others.
    pub fn noolara(&self) -> Option<String> {
        let up = "../".repeat(self.path.split('/').count());
        let keys = ["path", "git", "branch", "tag", "rev", "version", "package", "registry", "workspace"];
        let sources = keys.into_iter().filter_map(|key| {
            let value = match self.noolara.get(key)? {
                Value::String(path) if key == "path" && Path::new(path).is_relative() => Value::from(format!("{up}{path}")),
                value => value.clone(),
            };
            Some(format!("{key} = {value}"))
        });
        Some(sources.collect::<Vec<_>>().join(", ")).filter(|source| !source.is_empty())
    }

    /// The kind of database that it has.
    pub fn database(&self) -> &'static str {
        let features = self.noolara.get("features").and_then(Value::as_array);
        let has = |name: &str| features.is_some_and(|features| features.iter().any(|feature| feature.as_str() == Some(name)));
        match () {
            _ if has("postgres") => "postgresql",
            _ if has("mysql") => "mysql",
            _ => "sqlite",
        }
    }

    /// Where the engine is for Cargo.
    pub fn source(&self) -> String {
        format!("path = {}", Value::from(self.path.as_str()))
    }

    /// Add the engine to its dependencies and routes, and to the image that Docker builds of it.
    pub fn add(&self, name: &str, files: &Files) -> Result<()> {
        let (library, path) = (name.replace('-', "_"), &self.path);
        files.replace("Cargo.toml", "[dependencies]", &format!("[dependencies]\n{}", dependency(name, &self.source())))?;
        files.insert("src/routes.rs", "// noolara:routes", &format!("r.mount(\"/{library}\", {library}::engine());"))?;
        if files.read("Dockerfile").lines().any(|line| line == MANIFESTS) {
            let manifest = format!(
                "{MANIFESTS}\nCOPY {path}/Cargo.toml {path}/\nRUN cd {path} && mkdir -p src tests/system && touch src/lib.rs tests/system/main.rs"
            );
            files.replace("Dockerfile", MANIFESTS, &manifest)?;
        }
        if files.exists(".dockerignore") {
            files.append(".dockerignore", &format!("/{path}/tmp\n/{path}/log\n/{path}/storage\n"))?;
        }
        Ok(())
    }
}

/// The line of a new application's `Dockerfile` that is about what it depends on.
const MANIFESTS: &str = "COPY Cargo.toml Cargo.loc[k] ./";

/// What an application writes to take an engine, which leaves the choice of a database to it.
pub(super) fn dependency(name: &str, source: &str) -> String {
    format!("{name} = {{ {source}, default-features = false }}")
}

fn manifest_in(dir: &Path) -> Option<Table> {
    std::fs::read_to_string(dir.join("Cargo.toml")).ok()?.parse().ok()
}

/// The whole path without `..`, also if there is nothing at this place yet.
fn without_detours(path: &Path) -> Option<PathBuf> {
    let mut whole = PathBuf::new();
    for part in std::path::absolute(path).ok()?.components() {
        if part == Component::ParentDir {
            whole.pop();
        } else {
            whole.push(part);
        }
    }
    Some(whole)
}
