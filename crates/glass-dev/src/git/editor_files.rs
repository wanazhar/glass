//! Git-aware source discovery for the editor; tracked files remain visible.
use super::*;
impl GitService {
    pub(crate) fn editor_source_paths(&self) -> GitResult<Vec<String>> {
        let raw = self
            .run(
                &[
                    "ls-files",
                    "--cached",
                    "--others",
                    "--exclude-standard",
                    "-t",
                    "-z",
                ],
                "list editor source files",
            )?
            .stdout;
        let mut paths = std::collections::BTreeSet::new();
        for row in raw.split_terminator('\0').take(4096) {
            let Some((tag, path)) = row.split_once(' ') else {
                continue;
            };
            if tag == "?" && generated_editor_path(path) {
                continue;
            }
            let Ok(absolute) = self.asset_path(path, false) else {
                continue;
            };
            if std::fs::symlink_metadata(absolute)
                .is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
            {
                paths.insert(path.to_owned());
                if paths.len() == 512 {
                    break;
                }
            }
        }
        Ok(paths.into_iter().take(512).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn editor_listing_honors_ignores_negation_and_tracked_generated_files() {
        let root =
            std::env::temp_dir().join(crate::thread_store::random_id("editor-files").unwrap());
        std::fs::create_dir(&root).unwrap();
        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .current_dir(&root)
                    .args(args)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        };
        git(&["init", "-q"]);
        std::fs::write(
            root.join(".gitignore"),
            "ignored/*\n!ignored/keep.py\n__pycache__/\n*.pyc\n",
        )
        .unwrap();
        for name in [
            "normal.py",
            "ignored/drop.py",
            "ignored/keep.py",
            "__pycache__/cache.pyc",
            "tracked.pyc",
            ".glass/private-history.json",
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "fixture").unwrap();
        }
        git(&["add", "-f", "tracked.pyc"]);
        let service = GitService::open(&root).unwrap();
        let paths = service.editor_source_paths().unwrap();
        for name in ["normal.py", "ignored/keep.py", "tracked.pyc"] {
            assert!(paths.iter().any(|p| p == name), "{paths:?}");
        }
        for name in [
            "ignored/drop.py",
            "__pycache__/cache.pyc",
            ".glass/private-history.json",
        ] {
            assert!(!paths.iter().any(|p| p == name), "{paths:?}");
        }
        drop(service);
        std::fs::remove_dir_all(root).unwrap();
    }
}
