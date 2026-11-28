//! Lists the executables inside a watched folder, so the user can choose which
//! of them count as games.

use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;

/// Stop after this many directory entries: a whole drive picked by mistake
/// must not keep the dialog loading for minutes.
const MAX_ENTRIES: usize = 300_000;
/// Stop after this many distinct executable names.
const MAX_NAMES: usize = 2_000;
/// Locations kept per name; the UI shows one and counts the rest.
const MAX_PATHS: usize = 5;

/// All executables in the folder sharing one file name. Exclusions match by
/// file name, so they are switched together.
#[derive(Debug, Serialize, PartialEq)]
pub struct FolderExecutable {
    pub name: String,
    /// Paths relative to the folder, the first few of `count`.
    pub paths: Vec<String>,
    pub count: usize,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct FolderExecutables {
    /// Sorted by first location, so a game's executables sit together.
    pub items: Vec<FolderExecutable>,
    /// True if the scan stopped at a limit and the list is incomplete.
    pub truncated: bool,
}

/// Whether a file counts as an executable: `.exe` everywhere (Wine/Proton
/// games on Linux carry no execute bit), plus anything executable on Unix.
/// The metadata is only read for that Unix check, so most files cost no `stat`.
fn is_executable(entry: &std::fs::DirEntry) -> bool {
    let exe = Path::new(&entry.file_name())
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        exe || entry
            .metadata()
            .is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        exe
    }
}

/// Walks `root` (without following symlinks or junctions, which could loop or
/// leave the folder) and groups the executables found by file name.
pub fn list(root: &Path) -> Result<FolderExecutables, String> {
    if !root.is_dir() {
        return Err("not a folder".into());
    }
    let mut by_name: HashMap<String, FolderExecutable> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    let mut seen = 0usize;
    let mut truncated = false;

    'walk: while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            seen += 1;
            if seen > MAX_ENTRIES {
                truncated = true;
                break 'walk;
            }
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_symlink() {
                continue;
            }
            if kind.is_dir() {
                stack.push(entry.path());
                continue;
            }
            if !kind.is_file() || !is_executable(&entry) {
                continue;
            }
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .into_owned();
            let key = name.to_lowercase();
            if !by_name.contains_key(&key) && by_name.len() >= MAX_NAMES {
                truncated = true;
                continue;
            }
            let item = by_name.entry(key).or_insert_with(|| FolderExecutable {
                name,
                paths: Vec::new(),
                count: 0,
            });
            item.count += 1;
            // Keep the alphabetically first few, wherever the walk meets them.
            item.paths.push(rel);
            if item.paths.len() > MAX_PATHS {
                item.paths.sort_by_key(|p| p.to_lowercase());
                item.paths.truncate(MAX_PATHS);
            }
        }
    }

    let mut items: Vec<FolderExecutable> = by_name.into_values().collect();
    for item in &mut items {
        item.paths.sort_by_key(|p| p.to_lowercase());
        // Spelled as at its first location, not wherever the walk met it first.
        if let Some(file) = item.paths.first().and_then(|p| Path::new(p).file_name()) {
            item.name = file.to_string_lossy().into_owned();
        }
    }
    items.sort_by_key(|i| i.paths.first().map(|p| p.to_lowercase()));
    Ok(FolderExecutables { items, truncated })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn groups_executables_by_name_and_skips_other_files() {
        let root = std::env::temp_dir().join(format!("hz-folder-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for dir in ["A/bin", "B", "C"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        for file in ["A/bin/game.exe", "A/Crash.EXE", "B/crash.exe", "B/readme.txt", "C/b.exe"] {
            std::fs::write(root.join(file), b"").unwrap();
        }

        let found = list(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        assert!(!found.truncated);
        let names: Vec<&str> = found.items.iter().map(|i| i.name.as_str()).collect();
        // Sorted by first location: A/bin/game.exe, A/Crash.EXE, C/b.exe.
        assert_eq!(names, ["game.exe", "Crash.EXE", "b.exe"]);
        let crash = &found.items[1];
        assert_eq!(crash.count, 2);
        let sep = std::path::MAIN_SEPARATOR;
        assert_eq!(crash.paths, [format!("A{sep}Crash.EXE"), format!("B{sep}crash.exe")]);
    }

    #[test]
    fn keeps_the_alphabetically_first_paths_of_a_name() {
        let root = std::env::temp_dir().join(format!("hz-folder-scan-many-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dirs = ["h", "g", "f", "e", "d", "c", "b", "a"];
        for dir in dirs {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("x.exe"), b"").unwrap();
        }

        let found = list(&root).unwrap();
        let _ = std::fs::remove_dir_all(&root);

        let item = &found.items[0];
        assert_eq!(item.count, dirs.len());
        let sep = std::path::MAIN_SEPARATOR;
        let expected: Vec<String> = ["a", "b", "c", "d", "e"]
            .iter()
            .map(|d| format!("{d}{sep}x.exe"))
            .collect();
        assert_eq!(item.paths, expected);
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        assert!(list(Path::new("/definitely/not/here/hz")).is_err());
    }
}
