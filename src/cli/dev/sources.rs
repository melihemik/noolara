//! The files that the program is made of, and what becomes of them.

use super::build::Built;
use std::collections::{BTreeSet, HashMap};
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// How often to look at them. Whoever saves a file and goes to the browser needs longer.
const PAUSE: Duration = Duration::from_millis(250);
/// Many files may change one after the other, such as those of `git checkout`.
const CALM: Duration = Duration::from_millis(100);

pub(super) struct Sources {
    root: PathBuf,
    /// The directories of the crates that somebody may work on.
    crates: BTreeSet<PathBuf>,
    /// What the last program was made of, according to cargo.
    known: BTreeSet<PathBuf>,
    seen: HashMap<PathBuf, Seen>,
    /// What has changed and wasn't told yet.
    changed: BTreeSet<PathBuf>,
}

/// A file as it was the last time.
#[derive(Clone)]
struct Seen {
    modified: Option<SystemTime>,
    size: u64,
    digest: u64,
}

impl Sources {
    pub fn new(root: &Path) -> Sources {
        let mut sources = Sources {
            root: root.to_path_buf(),
            crates: BTreeSet::from([root.to_path_buf()]),
            known: BTreeSet::new(),
            seen: HashMap::new(),
            changed: BTreeSet::new(),
        };
        sources.look();
        sources.changed.clear();
        sources
    }

    /// Look after all that this is made of, which was built since then: cargo writes it down in a
    /// file next to each program.
    pub fn learn(&mut self, built: &Built, since: SystemTime) {
        if let Ok(programs) = &built.programs {
            self.known.clear();
            self.crates = BTreeSet::from([self.root.clone()]);
            for program in programs {
                let Ok(text) = std::fs::read_to_string(program.with_extension("d")) else { continue };
                // What a build script writes there comes from other files.
                let made = program.parent().unwrap_or(program);
                self.known.extend(ingredients(&text).into_iter().map(|file| self.root.join(file)).filter(|file| !file.starts_with(made)));
            }
        }
        // Without a program, all that was known still matters.
        self.crates.extend(built.crates.iter().cloned());

        let files = self.files();
        self.seen.retain(|file, _| files.contains(file));
        for file in files {
            if !self.seen.contains_key(&file)
                && let Some(seen) = look_at(&file, None)
            {
                if seen.modified.is_some_and(|time| time >= since) {
                    self.changed.insert(file.clone());
                }
                self.seen.insert(file, seen);
            }
        }
    }

    /// Whether something has changed while a program was built, which may not have it then.
    pub fn have_changed(&mut self) -> bool {
        self.look();
        // That was cargo itself.
        self.changed.retain(|file| !file.ends_with("Cargo.lock"));
        !self.changed.is_empty()
    }

    /// Wait until something changes, and nothing else does for a moment.
    pub async fn change(&mut self) {
        loop {
            tokio::time::sleep(if self.changed.is_empty() { PAUSE } else { CALM }).await;
            if !self.look() && !self.changed.is_empty() {
                return;
            }
        }
    }

    /// What has changed since the last time that somebody has asked: `src/models/post.rs and 2
    /// others have changed`.
    pub fn take_news(&mut self) -> Option<String> {
        let changed = std::mem::take(&mut self.changed);
        let first = changed.first()?;
        let first = first.strip_prefix(&self.root).unwrap_or(first).display();
        Some(match changed.len() - 1 {
            0 => format!("{first} has changed"),
            1 => format!("{first} and another file have changed"),
            others => format!("{first} and {others} others have changed"),
        })
    }

    /// Find out what has changed, appeared or gone, and whether there is anything.
    fn look(&mut self) -> bool {
        let mut before = std::mem::take(&mut self.seen);
        let mut changed = Vec::new();
        for file in self.files() {
            let old = before.remove(&file);
            let Some(new) = look_at(&file, old.as_ref()) else {
                changed.extend(old.map(|_| file));
                continue;
            };
            if old.is_none_or(|old| old.digest != new.digest) {
                changed.push(file.clone());
            }
            self.seen.insert(file, new);
        }
        changed.extend(before.into_keys());
        let is_news = !changed.is_empty();
        self.changed.extend(changed);
        is_news
    }

    /// All that a program may be made of. Views, assets and translations aren't among them: while
    /// somebody works on the application, it reads them again itself.
    fn files(&self) -> BTreeSet<PathBuf> {
        let mut files = self.known.clone();
        for dir in &self.crates {
            files.extend([dir.join("Cargo.toml"), dir.join("build.rs")]);
            collect(&dir.join("src"), &mut files);
        }
        if let Some(workspace) = self.root.ancestors().find(|dir| dir.join("Cargo.lock").is_file()) {
            files.extend([workspace.join("Cargo.lock"), workspace.join("Cargo.toml")]);
        }
        files.insert(self.root.join(".cargo/config.toml"));
        for dir in ["config", "config/environments", "config/credentials"] {
            files.extend(entries(&self.root.join(dir)).filter(|file| has_extension(file, &["toml", "enc", "key"]) && file.is_file()));
        }
        files
    }
}

/// None if there is no such file. The content only matters if there is a sign that it's another one,
/// because some programs write files that stay the same.
fn look_at(file: &Path, before: Option<&Seen>) -> Option<Seen> {
    let about = std::fs::metadata(file).ok().filter(|about| about.is_file())?;
    let (modified, size) = (about.modified().ok(), about.len());
    if let Some(before) = before.filter(|before| before.modified == modified && before.size == size) {
        return Some(before.clone());
    }
    let mut hasher = DefaultHasher::new();
    hasher.write(&std::fs::read(file).ok()?);
    Some(Seen { modified, size, digest: hasher.finish() })
}

/// The code in a directory and those below it.
fn collect(dir: &Path, files: &mut BTreeSet<PathBuf>) {
    for path in entries(dir) {
        if has_extension(&path, &["rs"]) {
            files.insert(path);
        } else if path.is_dir() && !path.is_symlink() {
            collect(&path, files);
        }
    }
}

/// What is in a directory, except for hidden files: editors write some.
fn entries(dir: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.filter(|entry| !entry.file_name().as_encoded_bytes().starts_with(b".")).map(|entry| entry.path())
}

fn has_extension(file: &Path, extensions: &[&str]) -> bool {
    file.extension().is_some_and(|extension| extensions.iter().any(|known| extension == *known))
}

/// The files in what cargo writes: `/blog/target/debug/blog: /blog/src/main.rs /blog/src/my\ file.rs`.
fn ingredients(text: &str) -> Vec<PathBuf> {
    let (_, files) = text.lines().next().and_then(|line| line.split_once(": ")).unwrap_or_default();
    // No path has a line break here.
    files.replace("\\ ", "\n").split(' ').filter(|file| !file.is_empty()).map(|file| file.replace('\n', " ").into()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, content: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// What has changed since the last time.
    fn news(sources: &mut Sources) -> String {
        sources.look();
        let root = sources.root.clone();
        let changed = std::mem::take(&mut sources.changed);
        let changed = changed.iter().map(|file| file.strip_prefix(&root).unwrap().to_str().unwrap().replace('\\', "/"));
        changed.collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn files_that_matter() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for file in ["Cargo.toml", "Cargo.lock", "src/main.rs", "src/models/post.rs", "config/settings.toml", "app/views/x.html"] {
            write(root, file, file);
        }
        let mut sources = Sources::new(root);
        assert_eq!(news(&mut sources), "", "all of them are known");

        write(root, "src/models/post.rs", "pub struct Post;");
        assert_eq!(news(&mut sources), "src/models/post.rs");
        write(root, "src/models/post.rs", "pub struct Post;");
        assert_eq!(news(&mut sources), "", "it's the same as before");
        write(root, "src/jobs/deep/clean.rs", "");
        write(root, "config/environments/development.toml", "");
        write(root, "build.rs", "");
        assert_eq!(news(&mut sources), "build.rs config/environments/development.toml src/jobs/deep/clean.rs", "new ones");
        std::fs::remove_dir_all(root.join("src/jobs")).unwrap();
        assert_eq!(news(&mut sources), "src/jobs/deep/clean.rs", "it's gone");

        for file in ["src/.#post.rs", "src/post.rs~", "app/views/x.html", "config/locales/en.toml", "tests/posts.rs", "target/debug/x.rs"] {
            write(root, file, "something else");
        }
        assert_eq!(news(&mut sources), "", "the program has nothing of them");
    }

    #[test]
    fn what_a_program_is_made_of() {
        assert_eq!(
            ingredients("/a b/x: /a/main.rs /a/my\\ file.rs\n\n/a/y: /a/y.rs\n"),
            [PathBuf::from("/a/main.rs"), "/a/my file.rs".into()]
        );
        assert!(ingredients("").is_empty() && ingredients("/a/x:\n").is_empty());

        let dir = tempfile::tempdir().unwrap();
        // Another crate, and a file that nobody would look for.
        let (app, shop) = (dir.path().join("my app"), dir.path().join("shop"));
        for (root, file) in [(&app, "Cargo.toml"), (&app, "src/main.rs"), (&app, "about.txt"), (&shop, "Cargo.toml"), (&shop, "src/lib.rs")]
        {
            write(root, file, file);
        }
        let mut sources = Sources::new(&app);
        let long_ago = SystemTime::now() - Duration::from_secs(60);
        let text = |file: PathBuf| file.display().to_string().replace(' ', "\\ ");
        let files = [app.join("src/main.rs"), app.join("about.txt"), shop.join("src/lib.rs"), app.join("target/debug/build/x/out/made.rs")];
        write(&app, "target/debug/build/x/out/made.rs", "");
        write(&app, "target/debug/app.d", &format!("{}: {}\n", text(app.join("target/debug/app")), files.map(text).join(" ")));

        let built = |programs| Built { programs, crates: [app.clone(), shop.clone()].into() };
        let app_is_built = || built(Ok(vec![app.join("target/debug/app")]));
        sources.learn(&app_is_built(), SystemTime::now() + Duration::from_secs(60));
        assert!(!sources.have_changed(), "these files were there before");
        write(&app, "about.txt", "new");
        assert!(sources.have_changed());
        assert_eq!(sources.take_news().unwrap(), "about.txt has changed");
        write(&shop, "src/models/product.rs", "");
        write(&shop, "src/lib.rs", "mod models;");
        write(&app, "target/debug/build/x/out/made.rs", "new");
        write(&app, "Cargo.lock", "");
        assert!(sources.have_changed());
        let news = sources.take_news().unwrap();
        assert!(news.contains("src/lib.rs and another file have changed"), "{news}");
        write(&app, "Cargo.lock", "new");
        assert!(!sources.have_changed(), "cargo has written it itself");
        assert_eq!(sources.take_news(), None);

        // What it's made of is known only now, but it may have changed since the build has begun.
        write(&app, "logo.txt", "");
        write(&app, "target/debug/app.d", &format!("app: {}\n", text(app.join("logo.txt"))));
        sources.learn(&app_is_built(), long_ago);
        assert_eq!(sources.take_news().unwrap(), "logo.txt has changed");

        // Without a program, both what it was made of and what was found out this time matters.
        let parts = dir.path().join("parts");
        write(&parts, "src/lib.rs", "");
        sources.learn(&Built { programs: Err(Vec::new()), crates: [parts.clone()].into() }, SystemTime::now() + Duration::from_secs(60));
        assert!(!sources.have_changed());
        for (root, file) in [(&parts, "src/lib.rs"), (&shop, "src/lib.rs"), (&app, "logo.txt")] {
            write(root, file, "repaired");
            assert!(sources.have_changed());
            assert!(sources.take_news().unwrap().ends_with(&format!("{file} has changed")));
        }
    }

    #[test]
    fn a_workspace_around_it() {
        let dir = tempfile::tempdir().unwrap();
        for file in ["Cargo.toml", "Cargo.lock", "site/Cargo.toml"] {
            write(dir.path(), file, "");
        }
        let mut sources = Sources::new(&dir.path().join("site"));
        write(dir.path(), "Cargo.toml", "[profile.dev]");
        assert!(sources.have_changed());
        assert!(sources.take_news().unwrap().ends_with("Cargo.toml has changed"));
    }

    #[tokio::test]
    async fn waiting_for_changes() {
        let dir = tempfile::tempdir().unwrap();
        write(dir.path(), "src/main.rs", "");
        let mut sources = Sources::new(dir.path());
        assert!(tokio::time::timeout(PAUSE * 2, sources.change()).await.is_err(), "nothing happens");
        let root = dir.path().to_path_buf();
        let writing = tokio::spawn(async move {
            for name in ["a", "b", "c"] {
                tokio::time::sleep(CALM / 2).await;
                write(&root, &format!("src/{name}.rs"), "");
            }
        });
        sources.change().await;
        writing.await.unwrap();
        assert_eq!(sources.take_news().unwrap(), "src/a.rs and 2 others have changed", "all of them at once");
    }
}
