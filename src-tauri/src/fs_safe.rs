//! Confined workspace file writes and metadata-preserving atomic replacement.
//!
//! Policies:
//! - **Ancestors:** Every existing ancestor component is traversed via directory-relative
//!   `openat(..., O_NOFOLLOW)` calls before any missing directory is created with `mkdirat`.
//!   Symlinks in ancestors are followed only if their target resolves strictly inside the
//!   canonical workspace root (with a loop depth bound). Escaping or broken ancestor symlinks
//!   fail before anything is created on disk.
//! - **Final symlink:** Valid symlinks whose target resolves strictly inside the workspace to
//!   a regular file are followed so saves update the target and preserve the symlink itself.
//!   Escaping or dangling final symlinks return an error and are never replaced.
//! - **Permissions:** Temporary files are created exclusively (`O_CREAT | O_EXCL`) with
//!   `0o600` permissions. Existing files keep their original mode (`fchmod` before rename).
//!   Newly created workspace files receive `0o644` before being linked into place.
//! - **Hard links:** Files with `nlink == 1` are replaced atomically via temp file, `fchmod`
//!   and `renameat`. Files with `nlink > 1` are written in-place (truncate + write) after
//!   verifying `(dev, ino)` so existing hard links stay linked to the same inode and preserve
//!   permissions.

use sha2::{Digest, Sha256};
use std::{
    ffi::{CString, OsStr, OsString},
    fs::File,
    io::{Read, Write},
    os::unix::{
        ffi::OsStrExt,
        io::{AsRawFd, FromRawFd, OwnedFd},
    },
    path::{Component, Path, PathBuf},
};

const MAX_SYMLINK_DEPTH: usize = 32;
const NEW_FILE_MODE: libc::mode_t = 0o644;
const TEMP_FILE_MODE: libc::mode_t = 0o600;
const MODE_MASK: libc::mode_t = 0o7777;

pub const CONFLICT_PREFIX: &str = "CONFLICT: ";

pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

fn to_cstring(s: &OsStr) -> Result<CString, String> {
    CString::new(s.as_bytes()).map_err(|_| "Path contains an interior NUL byte".to_owned())
}

fn last_io_err() -> std::io::Error {
    std::io::Error::last_os_error()
}

fn open_dir_root(root: &Path) -> Result<OwnedFd, String> {
    let c = to_cstring(root.as_os_str())?;
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return Err(format!("Cannot open workspace root: {}", last_io_err()));
    }
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

fn openat_dir_nofollow(dir: &OwnedFd, name: &OsStr) -> Result<OwnedFd, std::io::Error> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        Err(last_io_err())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn mkdirat_mode(dir: &OwnedFd, name: &OsStr) -> Result<(), std::io::Error> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let rc = unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o755) };
    if rc < 0 { Err(last_io_err()) } else { Ok(()) }
}

fn fstatat_nofollow(dir: &OwnedFd, name: &OsStr) -> Result<libc::stat, std::io::Error> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    let rc = unsafe {
        libc::fstatat(
            dir.as_raw_fd(),
            c.as_ptr(),
            st.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if rc < 0 {
        Err(last_io_err())
    } else {
        Ok(unsafe { st.assume_init() })
    }
}

fn fstat_fd(fd: &OwnedFd) -> Result<libc::stat, std::io::Error> {
    let mut st = std::mem::MaybeUninit::<libc::stat>::zeroed();
    let rc = unsafe { libc::fstat(fd.as_raw_fd(), st.as_mut_ptr()) };
    if rc < 0 {
        Err(last_io_err())
    } else {
        Ok(unsafe { st.assume_init() })
    }
}

fn readlinkat_os(dir: &OwnedFd, name: &OsStr) -> Result<PathBuf, std::io::Error> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let mut buf = vec![0u8; 1024];
    loop {
        let n = unsafe {
            libc::readlinkat(
                dir.as_raw_fd(),
                c.as_ptr(),
                buf.as_mut_ptr().cast::<libc::c_char>(),
                buf.len(),
            )
        };
        if n < 0 {
            return Err(last_io_err());
        }
        let n = n as usize;
        if n < buf.len() {
            buf.truncate(n);
            return Ok(PathBuf::from(OsStr::from_bytes(&buf)));
        }
        buf.resize(buf.len() * 2, 0);
    }
}

fn unlinkat_file(dir: &OwnedFd, name: &OsStr) {
    if let Ok(c) = CString::new(name.as_bytes()) {
        unsafe {
            libc::unlinkat(dir.as_raw_fd(), c.as_ptr(), 0);
        }
    }
}

fn openat_file_nofollow(
    dir: &OwnedFd,
    name: &OsStr,
    flags: libc::c_int,
    mode: libc::mode_t,
) -> Result<OwnedFd, std::io::Error> {
    let c = CString::new(name.as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            c.as_ptr(),
            flags | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            mode as libc::c_uint,
        )
    };
    if fd < 0 {
        Err(last_io_err())
    } else {
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }
}

fn is_symlink_entry(dir: &OwnedFd, name: &OsStr) -> bool {
    fstatat_nofollow(dir, name)
        .map(|st| (st.st_mode & libc::S_IFMT) == libc::S_IFLNK)
        .unwrap_or(false)
}

fn is_symlink_open_err(dir: &OwnedFd, name: &OsStr, err: &std::io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::ELOOP) | Some(libc::EMLINK) | Some(libc::ENOTDIR)
    ) && is_symlink_entry(dir, name)
}

/// Resolves a symlink target relative to `current_rel` inside `canonical_root`,
/// returning the normalized relative components from `canonical_root`, or an error
/// if the target escapes the workspace.
fn resolve_confined_symlink(
    canonical_root: &Path,
    current_rel: &[OsString],
    target: &Path,
) -> Result<Vec<OsString>, String> {
    let mut stack: Vec<OsString> = if target.is_absolute() {
        let stripped = target
            .strip_prefix(canonical_root)
            .map_err(|_| "path is outside the workspace".to_owned())?;
        let mut out = Vec::new();
        for comp in stripped.components() {
            match comp {
                Component::Normal(n) => out.push(n.to_os_string()),
                Component::CurDir => {}
                Component::ParentDir => {
                    if out.pop().is_none() {
                        return Err("path is outside the workspace".to_owned());
                    }
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err("path is outside the workspace".to_owned());
                }
            }
        }
        return Ok(out);
    } else {
        current_rel.to_vec()
    };

    for comp in target.components() {
        match comp {
            Component::Normal(n) => stack.push(n.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir => {
                if stack.pop().is_none() {
                    return Err("path is outside the workspace".to_owned());
                }
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err("path is outside the workspace".to_owned());
            }
        }
    }
    Ok(stack)
}

fn parse_relative_components(rel: &Path) -> Result<Vec<OsString>, String> {
    if rel.is_absolute() {
        return Err("Invalid relative path".to_owned());
    }
    let mut comps = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => comps.push(n.to_os_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err("Invalid relative path".to_owned());
            }
        }
    }
    if comps.is_empty() {
        return Err("Invalid file path".to_owned());
    }
    Ok(comps)
}

/// Creates a temp file exclusively (`0o600`), writes `bytes`, sets `final_mode`, and closes it.
fn write_temp_in_dir(
    dir: &OwnedFd,
    bytes: &[u8],
    final_mode: libc::mode_t,
) -> Result<OsString, String> {
    let tmp_name = OsString::from(format!(".levity-tmp-{}", uuid::Uuid::new_v4().simple()));
    let tmp_fd = openat_file_nofollow(
        dir,
        &tmp_name,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
        TEMP_FILE_MODE,
    )
    .map_err(|e| format!("Cannot create temporary file: {e}"))?;

    let write_res = (|| -> Result<(), String> {
        let mut file = unsafe { File::from_raw_fd(tmp_fd.as_raw_fd()) };
        let res = file.write_all(bytes).and_then(|_| file.flush());
        // Don't double-close: `OwnedFd` owns the descriptor.
        std::mem::forget(file);
        res.map_err(|e| e.to_string())?;
        let rc = unsafe { libc::fchmod(tmp_fd.as_raw_fd(), final_mode & MODE_MASK) };
        if rc < 0 {
            return Err(format!("Cannot set file permissions: {}", last_io_err()));
        }
        Ok(())
    })();

    drop(tmp_fd);
    if let Err(e) = write_res {
        unlinkat_file(dir, &tmp_name);
        return Err(e);
    }
    Ok(tmp_name)
}

fn replace_in_dir(
    dir: &OwnedFd,
    leaf: &OsStr,
    bytes: &[u8],
    expected_sha256: Option<&str>,
    allow_create: bool,
) -> Result<(), String> {
    match fstatat_nofollow(dir, leaf) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if !allow_create {
                return Err(format!(
                    "File does not exist: {}",
                    Path::new(leaf).display()
                ));
            }
            if expected_sha256.is_some() {
                return Err(format!(
                    "{CONFLICT_PREFIX}File was deleted on disk since you opened it."
                ));
            }
            let tmp_name = write_temp_in_dir(dir, bytes, NEW_FILE_MODE)?;
            let c_tmp = to_cstring(&tmp_name)?;
            let c_leaf = to_cstring(leaf)?;
            // `linkat` fails with EEXIST if another process created a file or symlink at `leaf`.
            let rc = unsafe {
                libc::linkat(
                    dir.as_raw_fd(),
                    c_tmp.as_ptr(),
                    dir.as_raw_fd(),
                    c_leaf.as_ptr(),
                    0,
                )
            };
            unlinkat_file(dir, &tmp_name);
            if rc < 0 {
                let err = last_io_err();
                if err.kind() == std::io::ErrorKind::AlreadyExists {
                    return Err(format!(
                        "{CONFLICT_PREFIX}File was created on disk concurrently."
                    ));
                }
                return Err(err.to_string());
            }
            Ok(())
        }
        Err(e) => Err(e.to_string()),
        Ok(st) => {
            let ftype = st.st_mode & libc::S_IFMT;
            if ftype == libc::S_IFDIR {
                return Err("Cannot overwrite a folder".to_owned());
            }
            if ftype != libc::S_IFREG {
                return Err("Cannot write to a non-regular file".to_owned());
            }

            // Open existing regular file with O_NOFOLLOW so we verify its identity and contents safely.
            let read_fd =
                openat_file_nofollow(dir, leaf, libc::O_RDONLY, 0).map_err(|e| e.to_string())?;
            let orig_st = fstat_fd(&read_fd).map_err(|e| e.to_string())?;
            if (orig_st.st_mode & libc::S_IFMT) != libc::S_IFREG {
                return Err("Cannot write to a non-regular file".to_owned());
            }
            if let Some(expected) = expected_sha256 {
                let mut current = Vec::new();
                let mut file = unsafe { File::from_raw_fd(read_fd.as_raw_fd()) };
                let read_res = file.read_to_end(&mut current);
                std::mem::forget(file);
                read_res.map_err(|e| e.to_string())?;
                if sha256_hex(&current) != expected {
                    return Err(format!(
                        "{CONFLICT_PREFIX}File has changed on disk since you opened it."
                    ));
                }
            }
            let orig_mode = orig_st.st_mode & MODE_MASK;
            let nlink = orig_st.st_nlink;
            drop(read_fd);

            if nlink > 1 {
                // Hard-linked file policy: update in-place to preserve hard links and permissions.
                let write_fd = openat_file_nofollow(dir, leaf, libc::O_WRONLY, 0)
                    .map_err(|e| e.to_string())?;
                let check_st = fstat_fd(&write_fd).map_err(|e| e.to_string())?;
                if check_st.st_dev != orig_st.st_dev || check_st.st_ino != orig_st.st_ino {
                    return Err(format!(
                        "{CONFLICT_PREFIX}File was replaced on disk while saving."
                    ));
                }
                let rc = unsafe { libc::ftruncate(write_fd.as_raw_fd(), 0) };
                if rc < 0 {
                    return Err(last_io_err().to_string());
                }
                let mut file = unsafe { File::from_raw_fd(write_fd.as_raw_fd()) };
                let res = file.write_all(bytes).and_then(|_| file.flush());
                std::mem::forget(file);
                res.map_err(|e| e.to_string())
            } else {
                let tmp_name = write_temp_in_dir(dir, bytes, orig_mode)?;
                let c_tmp = to_cstring(&tmp_name)?;
                let c_leaf = to_cstring(leaf)?;
                let rc = unsafe {
                    libc::renameat(
                        dir.as_raw_fd(),
                        c_tmp.as_ptr(),
                        dir.as_raw_fd(),
                        c_leaf.as_ptr(),
                    )
                };
                if rc < 0 {
                    let err = last_io_err();
                    unlinkat_file(dir, &tmp_name);
                    return Err(err.to_string());
                }
                Ok(())
            }
        }
    }
}

/// Safely writes a file confined strictly inside `root`.
///
/// Validates all existing ancestors before creating any missing subdirectories, uses
/// directory-relative operations (`openat`/`mkdirat`/`renameat` with `O_NOFOLLOW`),
/// follows in-workspace symlinks while rejecting escaping or dangling symlinks,
/// preserves file permissions and hard-link semantics, and optionally checks
/// `expected_sha256` against the current on-disk contents before writing.
pub fn write_workspace_file(
    root: &Path,
    rel: &Path,
    bytes: &[u8],
    expected_sha256: Option<&str>,
) -> Result<(), String> {
    let canonical_root = root
        .canonicalize()
        .map_err(|e| format!("workspace is unavailable: {e}"))?;
    let mut pending = parse_relative_components(rel)?;
    let mut symlink_depth = 0usize;
    // Once we follow a final symlink, we do NOT auto-create missing targets (broken symlinks fail).
    let mut allow_create = true;

    'restart: loop {
        if pending.is_empty() {
            return Err("Cannot overwrite a folder".to_owned());
        }
        let mut cur_fd = open_dir_root(&canonical_root)?;
        let mut cur_rel: Vec<OsString> = Vec::new();
        let last_idx = pending.len() - 1;

        for idx in 0..last_idx {
            let comp = &pending[idx];
            match openat_dir_nofollow(&cur_fd, comp) {
                Ok(next_fd) => {
                    cur_fd = next_fd;
                    cur_rel.push(comp.clone());
                }
                Err(e) if is_symlink_open_err(&cur_fd, comp, &e) => {
                    symlink_depth += 1;
                    if symlink_depth > MAX_SYMLINK_DEPTH {
                        return Err("Too many levels of symbolic links".to_owned());
                    }
                    let target = readlinkat_os(&cur_fd, comp).map_err(|er| er.to_string())?;
                    let mut resolved =
                        resolve_confined_symlink(&canonical_root, &cur_rel, &target)?;
                    resolved.extend_from_slice(&pending[idx + 1..]);
                    pending = resolved;
                    continue 'restart;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if !allow_create {
                        return Err("Cannot write through a broken symlink".to_owned());
                    }
                    match mkdirat_mode(&cur_fd, comp) {
                        Ok(()) => {}
                        Err(me) if me.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(me) => return Err(me.to_string()),
                    }
                    match openat_dir_nofollow(&cur_fd, comp) {
                        Ok(next_fd) => {
                            cur_fd = next_fd;
                            cur_rel.push(comp.clone());
                        }
                        Err(oe) if is_symlink_open_err(&cur_fd, comp, &oe) => {
                            symlink_depth += 1;
                            if symlink_depth > MAX_SYMLINK_DEPTH {
                                return Err("Too many levels of symbolic links".to_owned());
                            }
                            let target =
                                readlinkat_os(&cur_fd, comp).map_err(|er| er.to_string())?;
                            let mut resolved =
                                resolve_confined_symlink(&canonical_root, &cur_rel, &target)?;
                            resolved.extend_from_slice(&pending[idx + 1..]);
                            pending = resolved;
                            continue 'restart;
                        }
                        Err(oe) => return Err(oe.to_string()),
                    }
                }
                Err(e) => {
                    if e.raw_os_error() == Some(libc::ENOTDIR) {
                        return Err("Parent path is not a directory".to_owned());
                    }
                    return Err(e.to_string());
                }
            }
        }

        let leaf = &pending[last_idx];
        match fstatat_nofollow(&cur_fd, leaf) {
            Ok(st) if (st.st_mode & libc::S_IFMT) == libc::S_IFLNK => {
                symlink_depth += 1;
                if symlink_depth > MAX_SYMLINK_DEPTH {
                    return Err("Too many levels of symbolic links".to_owned());
                }
                let target = readlinkat_os(&cur_fd, leaf).map_err(|e| e.to_string())?;
                let resolved = resolve_confined_symlink(&canonical_root, &cur_rel, &target)?;
                if resolved.is_empty() {
                    return Err("Cannot overwrite a folder".to_owned());
                }
                // Follow in-workspace symlinks to their existing regular target; never replace
                // or create through a broken symlink.
                allow_create = false;
                pending = resolved;
                continue 'restart;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && !allow_create => {
                return Err("Cannot write through a broken symlink".to_owned());
            }
            _ => {
                return replace_in_dir(&cur_fd, leaf, bytes, expected_sha256, allow_create);
            }
        }
    }
}

/// Replaces an existing file at `path` while following symlinks to the intended target,
/// preserving permissions, and honoring the hard-link in-place policy.
/// Used by the local agent's `edit_file` tool (where absolute paths outside `cwd` are allowed).
pub fn replace_existing_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let target = path
        .canonicalize()
        .map_err(|e| format!("Cannot resolve target: {e}"))?;
    let parent = target
        .parent()
        .ok_or_else(|| "Invalid target path".to_owned())?;
    let leaf = target
        .file_name()
        .ok_or_else(|| "Invalid target path".to_owned())?;
    let dir_fd = open_dir_root(parent)?;
    replace_in_dir(&dir_fd, leaf, bytes, None, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn refuses_directory_creation_through_escaping_symlink_ancestor() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("escape")).unwrap();

        let err = write_workspace_file(
            root.path(),
            Path::new("escape/nested/dir/file.txt"),
            b"evil",
            None,
        )
        .unwrap_err();
        assert!(err.contains("outside"), "unexpected error: {err}");
        assert!(
            !outside.path().join("nested").exists(),
            "directory was created outside workspace!"
        );
    }

    #[test]
    fn refuses_replacing_escaping_or_dangling_final_symlink() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let outside_file = outside.path().join("secret.txt");
        std::fs::write(&outside_file, "original").unwrap();

        let escaping_link = root.path().join("out_link.txt");
        std::os::unix::fs::symlink(&outside_file, &escaping_link).unwrap();

        let err = write_workspace_file(root.path(), Path::new("out_link.txt"), b"pwned", None)
            .unwrap_err();
        assert!(err.contains("outside"), "unexpected error: {err}");
        assert!(
            escaping_link
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read_to_string(&outside_file).unwrap(), "original");

        let broken_link = root.path().join("broken.txt");
        std::os::unix::fs::symlink("missing_target.txt", &broken_link).unwrap();
        let err =
            write_workspace_file(root.path(), Path::new("broken.txt"), b"x", None).unwrap_err();
        assert!(err.contains("broken symlink"), "unexpected error: {err}");
        assert!(
            broken_link
                .symlink_metadata()
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!root.path().join("missing_target.txt").exists());
    }

    #[test]
    fn follows_in_workspace_symlink_and_preserves_permissions_and_symlink() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().join("script.sh");
        std::fs::write(&real, "#!/bin/sh\necho old\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o755)).unwrap();

        let link = root.path().join("alias.sh");
        std::os::unix::fs::symlink("script.sh", &link).unwrap();

        write_workspace_file(
            root.path(),
            Path::new("alias.sh"),
            b"#!/bin/sh\necho new\n",
            None,
        )
        .unwrap();

        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(&real).unwrap(),
            "#!/bin/sh\necho new\n"
        );
        let mode = real.metadata().unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o755);
    }

    #[test]
    fn preserves_restrictive_permissions_and_hard_links() {
        let root = tempfile::tempdir().unwrap();
        let secret = root.path().join("secret.key");
        std::fs::write(&secret, "v1").unwrap();
        std::fs::set_permissions(&secret, std::fs::Permissions::from_mode(0o600)).unwrap();

        write_workspace_file(root.path(), Path::new("secret.key"), b"v2", None).unwrap();
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "v2");
        assert_eq!(
            secret.metadata().unwrap().permissions().mode() & 0o777,
            0o600
        );

        let a = root.path().join("a.txt");
        let b = root.path().join("b.txt");
        std::fs::write(&a, "one").unwrap();
        std::fs::hard_link(&a, &b).unwrap();

        write_workspace_file(root.path(), Path::new("a.txt"), b"two", None).unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "two");
        assert_eq!(std::fs::read_to_string(&b).unwrap(), "two");
    }

    #[test]
    fn base_version_conflict_blocks_overwrite() {
        let root = tempfile::tempdir().unwrap();
        let f = root.path().join("note.md");
        std::fs::write(&f, "v1").unwrap();
        let v1_hash = sha256_hex(b"v1");

        // Agent edits the file on disk to v2.
        std::fs::write(&f, "v2").unwrap();

        let err = write_workspace_file(
            root.path(),
            Path::new("note.md"),
            b"user edit",
            Some(&v1_hash),
        )
        .unwrap_err();
        assert!(err.starts_with(CONFLICT_PREFIX), "unexpected error: {err}");
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "v2");

        // Force save (no expected hash) succeeds.
        write_workspace_file(root.path(), Path::new("note.md"), b"user edit", None).unwrap();
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "user edit");
    }

    #[test]
    fn allows_in_workspace_symlink_directory_and_replace_existing_follows_symlink() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("real_dir")).unwrap();
        std::os::unix::fs::symlink("real_dir", root.path().join("dir_link")).unwrap();

        write_workspace_file(
            root.path(),
            Path::new("dir_link/sub/new.txt"),
            b"inside",
            None,
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(root.path().join("real_dir/sub/new.txt")).unwrap(),
            "inside"
        );

        let target = root.path().join("run.sh");
        std::fs::write(&target, "#!/bin/sh\necho 1\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let sym = root.path().join("run_link.sh");
        std::os::unix::fs::symlink(&target, &sym).unwrap();

        replace_existing_file(&sym, b"#!/bin/sh\necho 2\n").unwrap();
        assert!(sym.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "#!/bin/sh\necho 2\n"
        );
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o755
        );
    }
}
