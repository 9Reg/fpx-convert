//! Writes the output beside its final name and never overwrites
//! (spec 0001, "Never overwrites"; the rules are mdi-convert spec 0001
//! §4.1's, copied): a temporary file in the output's folder, flushed, the
//! final name claimed with an exclusive create, the temporary file renamed
//! over its own claim. At the final name there is only ever nothing, the
//! empty claim, or the whole file. On any failure the run removes its own
//! temporary file and its own claim, and only those: a file is removed or
//! renamed only while it is still the one this run made. Once the rename
//! has succeeded the output is done; with two files (the output and its
//! report) the run is done once its last rename has succeeded, and until
//! then a file already renamed into place is the run's and is removed on a
//! fault while still ours. The cleanup is then off, and the folders' flush
//! that follows is best effort, its errors ignored.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Start of every temporary file's name: `.fpx-convert-<pid>-<k>.tmp`.
/// A caller can recognise a killed run's leftovers by it.
pub const TEMP_PREFIX: &str = ".fpx-convert-";
/// End of every temporary file's name.
pub const TEMP_SUFFIX: &str = ".tmp";
/// Temporary names tried (`k` = 0, 1, …) before giving up.
const TEMP_ATTEMPTS: u32 = 100;

/// Why the output was not written.
#[derive(Debug)]
pub enum WriteError {
    /// The final name exists, or the claim at it is no longer ours (exit 4).
    Exists,
    /// The file system refused a step (exit 5).
    Io(io::Error),
}

/// A failed write: why, and every file at a name the run made that is
/// still there (`ours`: could not be removed; not ours: replaced by
/// another process, or its identity could not be read; left untouched).
#[derive(Debug)]
pub struct WriteFailure {
    pub error: WriteError,
    /// Which file of the run the fault is at (0 for a run of one).
    pub index: usize,
    pub left_behind: Vec<LeftBehind>,
}

/// A file the run made a name for and that stays after a fault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeftBehind {
    pub path: PathBuf,
    pub ours: bool,
}

/// Whether anything (a file, a folder, a link, a dangling link) is at
/// `path`, looked up without following a link. The early check: advisory,
/// the claim decides.
pub fn exists(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Writes `bytes` to `output`, which must not exist.
pub fn write_new(output: &Path, bytes: &[u8]) -> Result<(), WriteFailure> {
    write_with(output, bytes, Hooks::default())
}

/// Writes several files as one run (the output and its `--report`): every
/// temporary file is written and flushed, then every name claimed, then
/// every temporary file renamed over its claim; any failure removes what
/// the run made (ours only), so one output is never left without the other
/// (mdi-convert spec 0001 §4.1, "Two outputs"). No name may exist.
/// [`WriteFailure::index`] says which of `files` the fault is at.
pub fn write_all_new(files: &[(&Path, &[u8])]) -> Result<(), WriteFailure> {
    write_many_with(files, Hooks::default())
}

type IdentityFn = Box<dyn FnMut(&File) -> io::Result<Identity>>;
type RenameFn = Box<dyn FnMut(&Path, &Path) -> io::Result<()>>;
type PathFn = Box<dyn FnMut(&Path) -> io::Result<()>>;

/// The steps a test can replace or watch (mdi-convert's `publish_with`
/// does the same); `Hooks::default()` is the real thing.
struct Hooks {
    /// Run before the checks and the renames.
    before_rename: Box<dyn FnMut()>,
    /// Reads a new file's identity from its handle.
    identity: IdentityFn,
    /// Renames a temporary file over its claim.
    rename: RenameFn,
    /// Flushes a folder after the renames.
    sync_dir: PathFn,
}

impl Default for Hooks {
    fn default() -> Hooks {
        Hooks {
            before_rename: Box::new(|| {}),
            identity: Box::new(identity),
            rename: Box::new(|from, to| std::fs::rename(from, to)),
            sync_dir: Box::new(sync_dir),
        }
    }
}

fn write_with(output: &Path, bytes: &[u8], hooks: Hooks) -> Result<(), WriteFailure> {
    write_many_with(&[(output, bytes)], hooks)
}

fn write_many_with(files: &[(&Path, &[u8])], mut hooks: Hooks) -> Result<(), WriteFailure> {
    let mut run = Run::default();
    match run.steps(files, &mut hooks) {
        Ok(()) => Ok(()),
        Err((index, error)) => Err(WriteFailure {
            error,
            index,
            left_behind: run.clean_up(),
        }),
    }
}

/// A file this run made, with the handle it was made through (kept open
/// so its inode cannot be given to another file while it is checked).
struct Made {
    path: PathBuf,
    file: Option<File>,
    /// `None` when the handle's identity could not be read: then nothing
    /// can be proved ours, so nothing is removed (the path is reported
    /// left behind, not ours).
    id: Option<Identity>,
    /// The length it must have, once known (`None`: a temporary file
    /// whose write failed part way).
    len: Option<u64>,
}

impl Made {
    fn is_ours(&self) -> bool {
        self.id
            .as_ref()
            .is_some_and(|id| is_ours(&self.path, id, self.len))
    }

    /// Removes the file if it is still ours; reports it if it stays.
    fn remove(mut self) -> Option<LeftBehind> {
        if !self.is_ours() {
            return exists(&self.path).unwrap_or(true).then(|| LeftBehind {
                path: self.path.clone(),
                ours: false,
            });
        }
        let removed = std::fs::remove_file(&self.path);
        self.file = None;
        removed.err().map(|_| LeftBehind {
            path: self.path.clone(),
            ours: true,
        })
    }
}

/// The files of one write, removed by [`Run::clean_up`] on failure (and
/// on a panic, by `Drop`).
#[derive(Default)]
struct Run {
    /// Temporary files, one per output, in order.
    temps: Vec<Option<Made>>,
    /// Claims, one per output, in order.
    claims: Vec<Option<Made>>,
    /// Outputs already renamed into place when a later step failed.
    renamed: Vec<Made>,
}

/// A fault: the index in the run's files, and what it was.
type Fault = (usize, WriteError);

impl Run {
    fn steps(&mut self, files: &[(&Path, &[u8])], hooks: &mut Hooks) -> Result<(), Fault> {
        // 1. Each temporary file beside its output, written and flushed.
        // Each file is recorded before its identity is read, so a read
        // that fails still leaves it to `clean_up` (reported, not removed).
        for (i, (output, bytes)) in files.iter().enumerate() {
            let at = |e: WriteError| (i, e);
            let (path, file) = create_temp(&dir_of(output)).map_err(|e| at(WriteError::Io(e)))?;
            let id = (hooks.identity)(&file).map_err(WriteError::Io);
            self.temps.push(Some(Made {
                path,
                id: id.as_ref().ok().copied(),
                file: Some(file),
                len: None,
            }));
            id.map_err(at)?;
            let temp = self
                .temps
                .last_mut()
                .and_then(Option::as_mut)
                .expect("pushed above");
            let mut file = temp.file.as_ref().expect("set above");
            file.write_all(bytes).map_err(|e| at(WriteError::Io(e)))?;
            flush(file).map_err(|e| at(WriteError::Io(e)))?;
            temp.len = Some(bytes.len() as u64);
        }

        // 2. The claims: an empty file made atomically at each final name.
        for (i, (output, _)) in files.iter().enumerate() {
            let at = |e: WriteError| (i, e);
            let claim = match OpenOptions::new().write(true).create_new(true).open(output) {
                Ok(f) => f,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(at(WriteError::Exists));
                }
                Err(e) => return Err(at(WriteError::Io(e))),
            };
            let id = (hooks.identity)(&claim).map_err(WriteError::Io);
            self.claims.push(Some(Made {
                path: output.to_path_buf(),
                id: id.as_ref().ok().copied(),
                file: Some(claim),
                len: Some(0),
            }));
            id.map_err(at)?;
        }

        // 3. The renames over the claims, each file checked still ours
        // just before its own rename (mdi-convert checks each so). A
        // claim's handle is closed first: a file system may refuse to
        // replace a file its client holds open. The temporary file's handle
        // moves to the renamed entry, so its inode cannot be given to
        // another file while the run may still remove it.
        (hooks.before_rename)();
        for (i, (output, bytes)) in files.iter().enumerate() {
            let (Some(temp), Some(claim)) = (self.temps[i].as_mut(), self.claims[i].as_mut())
            else {
                continue;
            };
            if !temp.is_ours() {
                return Err((
                    i,
                    WriteError::Io(io::Error::other(
                        "the temporary file was replaced by another process",
                    )),
                ));
            }
            if !claim.is_ours() {
                return Err((i, WriteError::Exists));
            }
            claim.file = None;
            let renamed = (hooks.rename)(&temp.path, output);
            // A rename that took effect but returned an error (a share's
            // lost reply) is done when the temporary name is gone and the
            // final name now holds our file. The first condition matters
            // where an inode is 0: the identity is then the length alone,
            // which another process's file can share.
            let took_effect = matches!(exists(&temp.path), Ok(false))
                && temp
                    .id
                    .as_ref()
                    .is_some_and(|id| is_ours(output, id, Some(bytes.len() as u64)));
            if let Err(e) = renamed
                && !took_effect
            {
                return Err((i, WriteError::Io(e)));
            }
            // In place: the claim was replaced by the rename and the
            // temporary name is gone; only a later fault removes it again.
            self.renamed.push(Made {
                path: output.to_path_buf(),
                id: temp.id,
                file: temp.file.take(),
                len: Some(bytes.len() as u64),
            });
            self.claims[i] = None;
            self.temps[i] = None;
        }

        // 4. Done: the outputs are in place. The cleanup is off, and the
        // folders' flush, which only makes the renames durable, is best
        // effort: a folder that cannot be opened or flushed (a share, a
        // folder that can be written but not listed) is no fault of the
        // output (mdi-convert spec 0001 §4.1).
        self.claims.clear();
        self.temps.clear();
        self.renamed.clear();
        let mut dirs: Vec<PathBuf> = Vec::new();
        for (output, _) in files {
            let dir = dir_of(output);
            if !dirs.contains(&dir) {
                let _ = (hooks.sync_dir)(&dir);
                dirs.push(dir);
            }
        }
        Ok(())
    }

    /// Removes every file of the run that is still ours; returns those
    /// that stay.
    fn clean_up(&mut self) -> Vec<LeftBehind> {
        std::mem::take(&mut self.renamed)
            .into_iter()
            .chain(std::mem::take(&mut self.claims).into_iter().flatten())
            .chain(std::mem::take(&mut self.temps).into_iter().flatten())
            .filter_map(Made::remove)
            .collect()
    }
}

/// The folder a final name is in (`.` for a bare name).
fn dir_of(output: &Path) -> PathBuf {
    match output.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

impl Drop for Run {
    fn drop(&mut self) {
        // Only reached with files left on a panic; failures clean up first.
        self.clean_up();
    }
}

/// Makes `.fpx-convert-<pid>-<k>.tmp` in `dir` with an exclusive create;
/// a name that exists is passed over.
fn create_temp(dir: &Path) -> io::Result<(PathBuf, File)> {
    let pid = std::process::id();
    for k in 0..TEMP_ATTEMPTS {
        let path = dir.join(format!("{TEMP_PREFIX}{pid}-{k}{TEMP_SUFFIX}"));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::other(format!(
        "no free temporary file name after {TEMP_ATTEMPTS} tries"
    )))
}

/// Best effort: the folder's entry reaches the disk. Called with its
/// result ignored; Windows std cannot open a folder.
fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        flush(&File::open(dir)?)
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

/// Flushes `file` to the device: `sync_all` (on macOS the full flush,
/// `F_FULLFSYNC`); on macOS, where that is refused as unsupported (`ENOTSUP`,
/// as `smbfs` does), plain `fsync(2)` through `rustix` instead. Any other
/// error is returned.
pub fn flush(file: &File) -> io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        full_or_plain(file.sync_all(), || {
            rustix::fs::fsync(file).map_err(io::Error::from)
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        file.sync_all()
    }
}

/// `ENOTSUP` on macOS (`<sys/errno.h>`); std reads it as
/// `ErrorKind::Unsupported`, which also covers `ENOSYS` and `EOPNOTSUPP`,
/// so the number is compared, not the kind.
#[cfg(any(target_os = "macos", test))]
const MACOS_ENOTSUP: i32 = 45;

/// `first` is the full flush's result; only when it is `ENOTSUP` is
/// `plain` (`fsync(2)`) called and its result returned.
#[cfg(any(target_os = "macos", test))]
fn full_or_plain(first: io::Result<()>, plain: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    match first {
        Err(e) if e.raw_os_error() == Some(MACOS_ENOTSUP) => plain(),
        other => other,
    }
}

/// What tells our file from another at the same name: device and inode,
/// read from our own handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Identity {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
fn identity(file: &File) -> io::Result<Identity> {
    use std::os::unix::fs::MetadataExt;
    let meta = file.metadata()?;
    Ok(Identity {
        dev: meta.dev(),
        ino: meta.ino(),
    })
}

#[cfg(not(unix))]
fn identity(_: &File) -> io::Result<Identity> {
    Ok(Identity { dev: 0, ino: 0 })
}

/// Whether `path` is still the file we made: a regular file (a link is
/// never followed) of length `len` when known, with our device and inode
/// (an inode of 0, as some network file systems give, leaves the length
/// to go on).
fn is_ours(path: &Path, id: &Identity, len: Option<u64>) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || len.is_some_and(|len| meta.len() != len) {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if id.ino != 0 && (meta.dev(), meta.ino()) != (id.dev, id.ino) {
            return false;
        }
    }
    #[cfg(not(unix))]
    let _ = id;
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "fpx-convert-write-beside-{}-{name}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// The temporary file of the run now going on, found by its name.
    fn the_temp_file(dir: &Path) -> PathBuf {
        let name = names(dir)
            .into_iter()
            .find(|n| n.starts_with(TEMP_PREFIX))
            .expect("a temporary file");
        dir.join(name)
    }

    fn not_ours(path: &Path) -> LeftBehind {
        LeftBehind {
            path: path.to_path_buf(),
            ours: false,
        }
    }

    /// Removes the files a test left, then the folder.
    fn tidy(dir: &Path) {
        for name in names(dir) {
            std::fs::remove_file(dir.join(name)).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn writes_the_whole_file_and_leaves_no_temporary_file() {
        let dir = temp_dir("ok");
        let out = dir.join("out.jpg");
        write_new(&out, b"hello").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"hello");
        assert_eq!(names(&dir), ["out.jpg"]);
        tidy(&dir);
    }

    #[test]
    fn an_existing_name_is_exists_and_untouched() {
        let dir = temp_dir("exists");
        let out = dir.join("out.jpg");
        std::fs::write(&out, b"keep me").unwrap();
        let err = write_new(&out, b"new").unwrap_err();
        assert!(matches!(err.error, WriteError::Exists));
        assert!(err.left_behind.is_empty());
        assert_eq!(std::fs::read(&out).unwrap(), b"keep me");
        assert_eq!(names(&dir), ["out.jpg"]);
        tidy(&dir);
    }

    #[test]
    fn a_missing_folder_is_io() {
        let dir = temp_dir("missing");
        let out = dir.join("no-such-folder").join("out.jpg");
        let err = write_new(&out, b"x").unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        assert!(err.left_behind.is_empty());
        tidy(&dir);
    }

    #[test]
    fn a_taken_temporary_name_is_passed_over() {
        let dir = temp_dir("taken");
        let taken = dir.join(format!(
            "{TEMP_PREFIX}{}-0{TEMP_SUFFIX}",
            std::process::id()
        ));
        std::fs::write(&taken, b"someone else's").unwrap();
        let out = dir.join("out.jpg");
        write_new(&out, b"mine").unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"mine");
        assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's");
        tidy(&dir);
    }

    #[test]
    fn a_file_not_ours_is_not_removed() {
        let dir = temp_dir("not-ours");
        let path = dir.join("f");
        // Our handle stays open, so the inode cannot be given to the
        // file another process then makes at the name.
        let file = File::create(&path).unwrap();
        let id = identity(&file).unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"").unwrap();
        let made = Made {
            path: path.clone(),
            file: Some(file),
            id: Some(id),
            len: Some(0),
        };
        assert_eq!(made.remove(), Some(not_ours(&path)));
        assert!(path.exists());
        tidy(&dir);
    }

    #[test]
    fn a_claim_replaced_by_another_file_is_neither_renamed_over_nor_removed() {
        let dir = temp_dir("claim-replaced");
        let out = dir.join("out.jpg");
        let out2 = out.clone();
        let hooks = Hooks {
            before_rename: Box::new(move || {
                std::fs::remove_file(&out2).unwrap();
                std::fs::write(&out2, b"").unwrap();
            }),
            ..Hooks::default()
        };
        let err = write_with(&out, b"mine", hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Exists));
        assert_eq!(err.left_behind, [not_ours(&out)]);
        // The other file is still there, untouched; our temporary file is gone.
        assert_eq!(names(&dir), ["out.jpg"]);
        assert!(std::fs::read(&out).unwrap().is_empty());
        tidy(&dir);
    }

    #[test]
    fn a_temporary_file_replaced_is_not_renamed_into_place() {
        let dir = temp_dir("temp-replaced");
        let out = dir.join("out.jpg");
        let dir2 = dir.clone();
        let hooks = Hooks {
            before_rename: Box::new(move || {
                let temp = the_temp_file(&dir2);
                std::fs::remove_file(&temp).unwrap();
                std::fs::write(&temp, b"4444").unwrap(); // the same length, another file
            }),
            ..Hooks::default()
        };
        let err = write_with(&out, b"mine", hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        // Our claim is removed; the other file stays, named and untouched.
        assert_eq!(err.left_behind.len(), 1);
        let temp = the_temp_file(&dir);
        assert_eq!(err.left_behind, [not_ours(&temp)]);
        assert_eq!(names(&dir), [temp.file_name().unwrap().to_string_lossy()]);
        assert_eq!(std::fs::read(&temp).unwrap(), b"4444");
        tidy(&dir);
    }

    #[test]
    fn a_failed_rename_removes_the_claim_and_the_temporary_file() {
        let dir = temp_dir("rename-fails");
        let out = dir.join("out.jpg");
        let hooks = Hooks {
            rename: Box::new(|_, _| Err(io::Error::other("refused"))),
            ..Hooks::default()
        };
        let err = write_with(&out, b"mine", hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        assert!(err.left_behind.is_empty());
        assert!(names(&dir).is_empty());
        tidy(&dir);
    }

    #[test]
    fn a_failed_folder_flush_keeps_the_output() {
        let dir = temp_dir("dir-flush-fails");
        let out = dir.join("out.jpg");
        let hooks = Hooks {
            sync_dir: Box::new(|_| Err(io::Error::from_raw_os_error(13))),
            ..Hooks::default()
        };
        write_with(&out, b"whole", hooks).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"whole");
        assert_eq!(names(&dir), ["out.jpg"]);
        tidy(&dir);
    }

    #[test]
    fn an_identity_that_cannot_be_read_leaves_the_temporary_file_reported() {
        let dir = temp_dir("identity-temp");
        let out = dir.join("out.jpg");
        let hooks = Hooks {
            identity: Box::new(|_| Err(io::Error::other("share dropped"))),
            ..Hooks::default()
        };
        let err = write_with(&out, b"mine", hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        // Nothing proves the file ours, so it stays, and is named.
        let temp = the_temp_file(&dir);
        assert_eq!(err.left_behind, [not_ours(&temp)]);
        assert_eq!(names(&dir), [temp.file_name().unwrap().to_string_lossy()]);
        tidy(&dir);
    }

    #[test]
    fn an_identity_that_cannot_be_read_leaves_the_claim_reported() {
        let dir = temp_dir("identity-claim");
        let out = dir.join("out.jpg");
        let mut calls = 0;
        let hooks = Hooks {
            identity: Box::new(move |file| {
                calls += 1;
                if calls == 1 {
                    identity(file)
                } else {
                    Err(io::Error::other("share dropped"))
                }
            }),
            ..Hooks::default()
        };
        let err = write_with(&out, b"mine", hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        // The temporary file was proved ours and is removed; the claim stays, named.
        assert_eq!(err.left_behind, [not_ours(&out)]);
        assert_eq!(names(&dir), ["out.jpg"]);
        tidy(&dir);
    }

    #[test]
    fn two_files_are_both_written_or_neither() {
        let dir = temp_dir("two");
        let (a, b) = (dir.join("out.jpg"), dir.join("out.json"));
        write_all_new(&[(&a, b"first"), (&b, b"second")]).unwrap();
        assert_eq!(std::fs::read(&a).unwrap(), b"first");
        assert_eq!(std::fs::read(&b).unwrap(), b"second");
        assert_eq!(names(&dir), ["out.jpg", "out.json"]);
        std::fs::remove_file(&a).unwrap();

        // The second name exists: the fault is at index 1, the first
        // output's claim and both temporary files are removed.
        let err = write_all_new(&[(&a, b"first"), (&b, b"third")]).unwrap_err();
        assert!(matches!(err.error, WriteError::Exists));
        assert_eq!(err.index, 1);
        assert!(err.left_behind.is_empty());
        assert_eq!(names(&dir), ["out.json"]);
        assert_eq!(std::fs::read(&b).unwrap(), b"second");
        tidy(&dir);
    }

    #[test]
    fn a_failed_second_rename_removes_the_first_output_too() {
        let dir = temp_dir("two-rename");
        let (a, b) = (dir.join("out.jpg"), dir.join("out.json"));
        let mut calls = 0;
        let hooks = Hooks {
            rename: Box::new(move |from, to| {
                calls += 1;
                if calls == 2 {
                    Err(io::Error::other("refused"))
                } else {
                    std::fs::rename(from, to)
                }
            }),
            ..Hooks::default()
        };
        let err = write_many_with(&[(&a, b"first"), (&b, b"second")], hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        assert_eq!(err.index, 1);
        assert!(err.left_behind.is_empty());
        assert!(names(&dir).is_empty());
        tidy(&dir);
    }

    #[test]
    fn a_first_output_replaced_before_a_failed_second_rename_is_not_removed() {
        let dir = temp_dir("two-foreign");
        let (a, b) = (dir.join("out.jpg"), dir.join("out.json"));
        let a2 = a.clone();
        let mut calls = 0;
        let hooks = Hooks {
            rename: Box::new(move |from, to| {
                calls += 1;
                if calls == 2 {
                    // Another process replaces the output (same length), then the rename fails.
                    std::fs::remove_file(&a2).unwrap();
                    std::fs::write(&a2, b"other").unwrap();
                    Err(io::Error::other("refused"))
                } else {
                    std::fs::rename(from, to)
                }
            }),
            ..Hooks::default()
        };
        let err = write_many_with(&[(&a, b"first"), (&b, b"second")], hooks).unwrap_err();
        assert_eq!(err.index, 1);
        assert_eq!(err.left_behind, [not_ours(&a)]);
        assert_eq!(std::fs::read(&a).unwrap(), b"other");
        assert_eq!(names(&dir), ["out.jpg"]);
        tidy(&dir);
    }

    #[test]
    fn a_rename_that_took_effect_but_failed_is_still_ours() {
        let dir = temp_dir("took-effect");
        let (a, b) = (dir.join("out.jpg"), dir.join("out.json"));
        let mut calls = 0;
        let hooks = Hooks {
            rename: Box::new(move |from, to| {
                calls += 1;
                std::fs::rename(from, to)?;
                if calls == 2 {
                    Err(io::Error::other("lost reply"))
                } else {
                    Ok(())
                }
            }),
            ..Hooks::default()
        };
        // The rename that returned an error did take effect: both files are in place.
        write_many_with(&[(&a, b"first"), (&b, b"second")], hooks).unwrap();
        assert_eq!(std::fs::read(&b).unwrap(), b"second");
        assert_eq!(names(&dir), ["out.jpg", "out.json"]);
        tidy(&dir);
    }

    #[test]
    fn a_failed_rename_is_not_done_where_the_inode_is_zero_and_a_foreign_file_has_our_length() {
        let zero = || -> IdentityFn { Box::new(|_| Ok(Identity { dev: 0, ino: 0 })) };
        // One file: a fault, the foreign file kept and named, ours removed.
        let dir = temp_dir("zero-one");
        let out = dir.join("out.jpg");
        let out2 = out.clone();
        let hooks = Hooks {
            identity: zero(),
            rename: Box::new(move |_, _| {
                std::fs::remove_file(&out2).unwrap();
                std::fs::write(&out2, b"other").unwrap();
                Err(io::Error::other("refused"))
            }),
            ..Hooks::default()
        };
        let err = write_with(&out, b"first", hooks).unwrap_err();
        assert!(matches!(err.error, WriteError::Io(_)));
        assert_eq!(err.left_behind, [not_ours(&out)]);
        assert_eq!(std::fs::read(&out).unwrap(), b"other");
        assert_eq!(names(&dir), ["out.jpg"]);
        tidy(&dir);

        // Two files, the second rename failing too: the foreign output stays.
        let dir = temp_dir("zero-two");
        let (a, b) = (dir.join("out.jpg"), dir.join("out.json"));
        let a2 = a.clone();
        let mut calls = 0;
        let hooks = Hooks {
            identity: zero(),
            rename: Box::new(move |_, _| {
                calls += 1;
                if calls == 1 {
                    std::fs::remove_file(&a2).unwrap();
                    std::fs::write(&a2, b"other").unwrap();
                }
                Err(io::Error::other("refused"))
            }),
            ..Hooks::default()
        };
        let err = write_many_with(&[(&a, b"first"), (&b, b"second")], hooks).unwrap_err();
        assert_eq!(err.index, 0);
        assert!(err.left_behind.contains(&not_ours(&a)), "{err:?}");
        assert_eq!(std::fs::read(&a).unwrap(), b"other");
        assert!(!names(&dir).iter().any(|n| n.ends_with(".tmp")));
        tidy(&dir);
    }

    #[test]
    fn the_second_claim_or_temporary_file_replaced_is_not_renamed() {
        for claim in [true, false] {
            let dir = temp_dir(if claim { "second-claim" } else { "second-temp" });
            let (a, b) = (dir.join("out.jpg"), dir.join("out.json"));
            let (b2, dir2) = (b.clone(), dir.clone());
            let hooks = Hooks {
                before_rename: Box::new(move || {
                    let target = if claim {
                        b2.clone()
                    } else {
                        // The second temporary file: the later of the two names.
                        let mut temps: Vec<String> = names(&dir2)
                            .into_iter()
                            .filter(|n| n.starts_with(TEMP_PREFIX))
                            .collect();
                        temps.sort();
                        dir2.join(temps.pop().unwrap())
                    };
                    std::fs::remove_file(&target).unwrap();
                    std::fs::write(&target, if claim { &b""[..] } else { &b"6666666"[..] })
                        .unwrap();
                }),
                ..Hooks::default()
            };
            let err = write_many_with(&[(&a, b"first"), (&b, b"second")], hooks).unwrap_err();
            assert_eq!(err.index, 1, "claim={claim}");
            assert_eq!(err.left_behind.len(), 1, "claim={claim}");
            assert!(!err.left_behind[0].ours);
            // The first output was never renamed in: its claim is gone.
            assert!(!a.exists(), "claim={claim}");
            let expect = if claim {
                WriteError::Exists
            } else {
                WriteError::Io(io::Error::other(""))
            };
            assert_eq!(
                std::mem::discriminant(&err.error),
                std::mem::discriminant(&expect)
            );
            let left = err.left_behind[0].path.clone();
            assert!(left.exists());
            std::fs::remove_file(&left).unwrap();
            tidy(&dir);
        }
    }

    /// R8: the full flush's `ENOTSUP` is the one error that makes the plain
    /// `fsync(2)` call.
    #[test]
    fn the_flush_falls_back_on_enotsup_only() {
        let mut calls = 0;
        let r = full_or_plain(Err(io::Error::from_raw_os_error(MACOS_ENOTSUP)), || {
            calls += 1;
            Ok(())
        });
        assert!(r.is_ok());
        assert_eq!(calls, 1);
        let r = full_or_plain(Err(io::Error::from_raw_os_error(5)), || {
            calls += 1;
            Ok(())
        });
        assert_eq!(r.unwrap_err().raw_os_error(), Some(5));
        assert!(full_or_plain(Ok(()), || unreachable!()).is_ok());
        assert_eq!(calls, 1);
    }

    #[test]
    fn flush_and_sync_dir_work_on_a_real_file_and_folder() {
        let dir = temp_dir("flush");
        let file = File::create(dir.join("f")).unwrap();
        flush(&file).unwrap();
        drop(file);
        #[cfg(unix)]
        sync_dir(&dir).unwrap();
        tidy(&dir);
    }
}
