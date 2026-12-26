//! Path resolution as the kernel would do it, and the files that guard the guard.

use std::path::{Component, Path, PathBuf};

const MAX_LINKS: usize = 40;

const PROFILES: &[&str] = &[
    ".zshrc",
    ".zshenv",
    ".zprofile",
    ".zlogin",
    ".zlogout",
    ".bashrc",
    ".bash_profile",
    ".bash_login",
    ".bash_logout",
    ".bash_aliases",
    ".profile",
    ".kshrc",
    ".cshrc",
    ".tcshrc",
    ".gitconfig",
    "config.fish",
];

/// Follows symlinks component by component, including dangling ones and names that do not exist
/// yet, so that nothing can point out of the workspace unnoticed.
pub(crate) fn resolve(path: &Path) -> PathBuf {
    if let Ok(canonical) = std::fs::canonicalize(path) {
        return canonical;
    }
    let mut links = 0;
    let mut resolved = PathBuf::new();
    walk(path, &mut resolved, &mut links);
    resolved
}

fn walk(path: &Path, resolved: &mut PathBuf, links: &mut usize) {
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                resolved.pop();
            }
            Component::Normal(name) => {
                resolved.push(name);
                match std::fs::read_link(&resolved) {
                    Ok(target) if *links < MAX_LINKS => {
                        *links += 1;
                        resolved.pop();
                        if target.is_absolute() {
                            resolved.clear();
                        }
                        walk(&target, resolved, links);
                    }
                    Ok(_) => {}
                    Err(_) => {
                        if let Ok(canonical) = std::fs::canonicalize(&resolved) {
                            *resolved = canonical;
                        }
                    }
                }
            }
        }
    }
}

/// The part of `path` below `root`, comparing directory identity so that a differently cased
/// spelling on a case-insensitive volume is still recognised.
pub(crate) fn relative_to(path: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(relative) = path.strip_prefix(root) {
        return Some(relative.to_path_buf());
    }
    let ancestor = path
        .ancestors()
        .find(|ancestor| same_directory(ancestor, root))?;
    path.strip_prefix(ancestor).ok().map(Path::to_path_buf)
}

#[cfg(unix)]
fn same_directory(left: &Path, right: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (std::fs::metadata(left), std::fs::metadata(right)) {
        (Ok(left), Ok(right)) => left.dev() == right.dev() && left.ino() == right.ino(),
        _ => false,
    }
}

#[cfg(not(unix))]
fn same_directory(left: &Path, right: &Path) -> bool {
    left.to_string_lossy().to_lowercase() == right.to_string_lossy().to_lowercase()
}

/// Git internals, ocode's own permission files and shell start-up files.
pub(crate) fn is_protected(path: &Path) -> bool {
    let names: Vec<String> = path
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect();
    let guarded_directory = names.iter().enumerate().any(|(index, name)| {
        name == ".git"
            || (name == ".ocode"
                && names
                    .get(index + 1)
                    .is_none_or(|next| next == "config.toml" || next == "permissions"))
    });
    guarded_directory
        || names
            .last()
            .is_some_and(|name| PROFILES.contains(&name.as_str()))
}

/// The paths a command word may name: itself, or the value of `--flag=path` and `of=path`.
pub(crate) fn candidates(word: &str) -> impl Iterator<Item = &str> {
    let value = word.split_once('=').map(|(_, value)| value);
    let whole = (!word.starts_with('-')).then_some(word);
    [whole, value]
        .into_iter()
        .flatten()
        .filter(|candidate| !candidate.is_empty() && !candidate.contains("://"))
}

/// The word's path when it leads out of the workspace.
pub(crate) fn outside(word: &str, cwd: &Path, root: &Path) -> Option<String> {
    candidates(word)
        .find(|candidate| {
            if crate::command::is_device_path(candidate) {
                return false;
            }
            let home = candidate.starts_with('~')
                || candidate.starts_with("$HOME")
                || candidate.starts_with("${HOME");
            if home {
                return true;
            }
            let path = Path::new(candidate);
            let climbs = path
                .components()
                .any(|component| component == Component::ParentDir);
            (path.is_absolute() || candidate.starts_with('/') || climbs)
                && relative_to(&resolve(&cwd.join(path)), root).is_none()
        })
        .map(str::to_owned)
}
