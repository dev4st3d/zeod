pub(crate) mod accessibility;
pub(crate) mod agent_bridge;
pub(crate) mod agent_instructions;
pub(crate) mod agy;
pub(crate) mod app_update;
pub(crate) mod appearance;
pub mod atomic_file;
pub(crate) mod capabilities;
pub(crate) mod clipboard;
pub(crate) mod codex;
pub(crate) mod elicitation;
pub(crate) mod file_operations;
pub(crate) mod keymap;
pub(crate) mod paths;
pub(crate) mod project_files;
pub(crate) mod project_git;
pub(crate) mod project_root;
pub mod terminal;
pub(crate) mod terminal_engine;
pub(crate) mod terminal_font;
pub(crate) mod terminal_grid;
pub(crate) mod terminal_links;
pub(crate) mod terminal_shell;
pub(crate) mod terminal_workspace;
pub(crate) mod window_state;

#[cfg(test)]
pub(crate) mod test_support {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_TEST: AtomicU64 = AtomicU64::new(1);

    pub(crate) struct TestDir(pub(crate) PathBuf);

    impl TestDir {
        pub(crate) fn new(prefix: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "zeod-{prefix}-{}-{}",
                std::process::id(),
                NEXT_TEST.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir_all(&path).unwrap();
            Self(fs::canonicalize(&path).unwrap_or(path))
        }

        pub(crate) fn join(&self, path: impl AsRef<Path>) -> PathBuf {
            self.0.join(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
}
