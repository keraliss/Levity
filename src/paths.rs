use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// Resolve an existing workspace path; canonicalisation also catches symlink escapes.
pub fn resolve(root: &Path, relative: &Path) -> Result<PathBuf> {
    let root = root.canonicalize().context("workspace is unavailable")?;
    let path = root
        .join(relative)
        .canonicalize()
        .context("path is unavailable")?;
    if !path.starts_with(&root) {
        bail!("path is outside the workspace");
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn confines_paths_and_symlinks() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("inside"), "ok").unwrap();
        assert!(resolve(root.path(), Path::new("inside")).is_ok());
        assert!(resolve(root.path(), outside.path()).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(outside.path(), root.path().join("link")).unwrap();
            assert!(resolve(root.path(), Path::new("link")).is_err());
        }
    }
}
