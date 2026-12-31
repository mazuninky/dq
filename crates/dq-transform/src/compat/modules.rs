//! Where modules and data files are found, and what is in them.

use std::path::{Path, PathBuf};

use jaq_json::{Map, Val};

use super::print::bytes;
use super::read;
use super::source::{Header, parse, prepare};

/// Where jq looks when no directory is given.
const DEFAULT_DIRS: [&str; 3] = ["~/.jq", "$ORIGIN/../lib/jq", "$ORIGIN/../lib"];

/// The directories a program takes its modules from.
#[derive(Clone, Debug, Default)]
pub struct Library {
    /// In the order they are searched; `None` for jq's own.
    pub dirs: Option<Vec<String>>,
    /// What `~` stands for, and where a file `.jq` with definitions for
    /// every program may be.
    pub home: Option<PathBuf>,
    /// The directory of the binary: what `$ORIGIN` stands for.
    pub origin: Option<PathBuf>,
    /// The directory of the program, when it is in a file: where a relative
    /// path in its imports begins.
    pub program: Option<PathBuf>,
}

/// What an import asks for besides its name.
pub(super) struct Wanted {
    pub(super) search: Option<Vec<String>>,
    pub(super) raw: bool,
    pub(super) optional: bool,
}

impl Wanted {
    pub(super) fn new(meta: Option<&Val>) -> Self {
        let field = |name: &'static str| match meta {
            Some(Val::Obj(map)) => map.get(&Val::utf8_str(name)).cloned(),
            _ => None,
        };
        let text = |v: &Val| match v {
            Val::TStr(s) => Some(String::from_utf8_lossy(s).into_owned()),
            _ => None,
        };
        Self {
            search: field("search").map(|v| match &v {
                Val::Arr(dirs) => dirs.iter().filter_map(text).collect(),
                v => text(v).into_iter().collect(),
            }),
            raw: field("raw") == Some(Val::Bool(true)),
            optional: field("optional") == Some(Val::Bool(true)),
        }
    }
}

fn strings<S: AsRef<str>>(items: &[S]) -> Val {
    let items = items.iter();
    items.map(|s| Val::from(s.as_ref().to_owned())).collect()
}

/// Whether `name` may name a module: a path that only goes down.
fn check(name: &str) -> Result<(), String> {
    if name.contains('\0') {
        return Err("Module path contains a NUL byte".to_owned());
    }
    if name.contains('\\') {
        return Err(format!(
            "Modules must be named by relative paths using '/', not '\\' ({name})"
        ));
    }
    let parts: Vec<_> = name.split('/').collect();
    if parts.contains(&"..") {
        return Err(format!(
            "Relative paths to modules may not traverse to parent directories ({name})"
        ));
    }
    if parts.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(format!(
            "module names must not have equal consecutive components: {name}"
        ));
    }
    Ok(())
}

impl Library {
    /// The directories as they were given.
    pub(super) fn search_list(&self) -> Val {
        match &self.dirs {
            Some(dirs) => strings(dirs),
            None => strings(&DEFAULT_DIRS),
        }
    }

    /// `dir` with `~` and `$ORIGIN` replaced; a relative one begins at the
    /// module that names it.
    fn expand(&self, dir: &str, from: Option<&Path>) -> Option<PathBuf> {
        let below = |prefix: &str| {
            let rest = dir.strip_prefix(prefix)?;
            match rest.strip_prefix('/') {
                Some(rest) => Some(rest),
                None => rest.is_empty().then_some(""),
            }
        };
        if let Some(rest) = below("~") {
            return Some(self.home.as_ref()?.join(rest));
        }
        if let Some(rest) = below("$ORIGIN") {
            return Some(self.origin.as_ref()?.join(rest));
        }
        Some(match from {
            Some(from) if dir != "." => from.join(dir),
            _ => PathBuf::from(dir),
        })
    }

    /// The file of the module `name`, for the module in the directory
    /// `from`.
    pub(super) fn find(
        &self,
        name: &str,
        search: Option<&[String]>,
        extension: &str,
        from: Option<&Path>,
    ) -> Result<PathBuf, String> {
        check(name)?;
        let dirs: Vec<&str> = match (search, &self.dirs) {
            (Some(search), _) => search.iter().map(|dir| &**dir).collect(),
            (None, Some(dirs)) => dirs.iter().map(|dir| &**dir).collect(),
            (None, None) => DEFAULT_DIRS.to_vec(),
        };
        let here = search.is_none().then_some(".");
        let last = name.rsplit('/').next().unwrap_or(name);
        here.into_iter()
            .chain(dirs)
            .filter(|dir| !dir.is_empty())
            .filter_map(|dir| self.expand(dir, from))
            .flat_map(|dir| {
                [
                    dir.join(format!("{name}.{extension}")),
                    dir.join(format!("{name}/jq/main.{extension}")),
                    dir.join(format!("{name}/{last}.{extension}")),
                ]
            })
            .find(|path| path.is_file())
            .map(|path| path.canonicalize().unwrap_or(path))
            .ok_or_else(|| format!("module not found: {name}"))
    }

    /// The file with definitions for every program.
    pub(super) fn personal(&self) -> Option<PathBuf> {
        let path = self.home.as_ref()?.join(".jq");
        path.is_file().then_some(path)
    }

    /// `modulemeta`: what the header of a module says, and its definitions.
    pub(super) fn describe(&self, name: &Val) -> Result<Val, String> {
        let Val::TStr(_) = name else {
            return Err("modulemeta input module name must be a string".to_owned());
        };
        let name = String::from_utf8_lossy(bytes(name));
        let search = match &self.dirs {
            Some(dirs) => dirs.clone(),
            None => DEFAULT_DIRS.map(str::to_owned).to_vec(),
        };
        let path = self.find(&name, Some(&search), "jq", None)?;
        let text = prepare(&read_text(&path)?);
        let parsed = parse(&text, true).map_err(|fault| {
            let error = fault.render(&text, &path.to_string_lossy());
            format!("jq: error: {error}")
        })?;
        let mut meta = match &parsed.header.meta {
            Some(Val::Obj(meta)) => (**meta).clone(),
            _ => Map::default(),
        };
        let defs: Vec<_> = parsed
            .defs
            .iter()
            .map(|def| format!("{}/{}", def.name, def.args.len()))
            .collect();
        meta.insert(Val::utf8_str("deps"), dependencies(&parsed.header));
        meta.insert(Val::utf8_str("defs"), strings(&defs));
        Ok(Val::obj(meta))
    }
}

fn dependencies(header: &Header<'_>) -> Val {
    let describe = |import: &super::source::Import<'_>| {
        let mut meta = match &import.meta {
            Some(Val::Obj(meta)) => (**meta).clone(),
            _ => Map::default(),
        };
        let mut put = |name: &'static str, v| meta.insert(Val::utf8_str(name), v);
        if let Some(name) = import.name {
            let name = name.trim_start_matches('$').to_owned();
            put("as", Val::from(name));
        }
        let is_data = import.name.is_some_and(|name| name.starts_with('$'));
        put("is_data", Val::Bool(is_data));
        put("relpath", Val::from(import.path.clone()));
        Val::obj(meta)
    };
    header.imports.iter().map(describe).collect()
}

pub(super) fn read_text(path: &Path) -> Result<String, String> {
    match std::fs::read(path) {
        Ok(text) => Ok(String::from_utf8_lossy(&text).into_owned()),
        Err(e) => Err(format!("Could not open {}: {e}", path.display())),
    }
}

/// The values in a data file, or its text.
pub(super) fn read_data(path: &Path, raw: bool) -> Result<Val, String> {
    let fail = |e| format!("error loading data file {}: {e}", path.display());
    let text = std::fs::read(path).map_err(|e| fail(e.to_string()))?;
    if raw {
        return Ok(read::string(&text));
    }
    read::parse_all(&text).map_err(fail)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_go_down_only() {
        assert_eq!(check("a/b"), Ok(()));
        for (name, beginning) in [
            ("../a", "Relative paths"),
            ("a\\b", "Modules must be named"),
            ("a/a", "module names must not have equal"),
            ("a\0", "Module path contains a NUL"),
        ] {
            assert!(check(name).unwrap_err().starts_with(beginning), "{name}");
        }
    }

    #[test]
    fn directories_are_expanded() {
        let library = Library {
            home: Some("/home".into()),
            ..Library::default()
        };
        let from = Some(Path::new("/lib"));
        for (dir, expected) in [
            ("~/.jq", Some("/home/.jq")),
            ("$ORIGIN/x", None),
            ("x", Some("/lib/x")),
            (".", Some(".")),
            ("/x", Some("/x")),
        ] {
            assert_eq!(library.expand(dir, from), expected.map(PathBuf::from));
        }
    }

    #[test]
    fn what_is_not_there_is_said() {
        let library = Library::default();
        let error = library.find("nope", None, "jq", None).unwrap_err();
        assert_eq!(error, "module not found: nope");
        assert!(read_data(Path::new("/nope"), false).is_err());
    }
}
