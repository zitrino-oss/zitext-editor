//! Saving a document without changing who can read it or where it ends up.
//!
//! A save writes a new file beside the document and renames it over the
//! original, so a crash never leaves half a document. That has two risks:
//!
//! - The new file starts out with an owner, group and access list of its own.
//!   It is given the original's before any text is written to it. Where that
//!   is not possible, the original is overwritten in place instead.
//! - Somebody else who can write to a parent folder could swap the folder for
//!   a link while the save is running. The folder is therefore opened once,
//!   its real location is checked, and every later step uses that handle.

#[cfg(not(unix))]
use crate::persist_with_retry;
use crate::{sweep_stale_temp_files, TEMP_WRITE_PREFIX};
#[cfg(unix)]
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use tempfile::NamedTempFile;

const FOLDER_CHANGED: &str = "The folder this file is in was moved or replaced, so nothing was \
     saved there. Open the file again, or use Save As.";
const NOT_A_FILE: &str = "Only regular files can be saved.";

/// Replaces the document at `path`, or creates it. `allowed` is asked about
/// the document's real location, once the folder can no longer be swapped.
pub(crate) fn save_document(
    path: &Path,
    bytes: &[u8],
    allowed: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    let folder = DocumentFolder::open(path, allowed)?;
    let original = folder.original()?;
    // Replacing a file with several hard links would detach this name from
    // the others, which would keep the old text.
    if original.as_ref().is_some_and(Original::has_other_links) {
        return folder.write_in_place(bytes);
    }
    let mut temp = match folder.create_temp(original.is_some()) {
        Ok(temp) => temp,
        // The folder does not allow new files, but the document itself may
        // still be writable (shared folders with per-file permissions).
        Err(error) if error.kind() == ErrorKind::PermissionDenied && original.is_some() => {
            return folder.write_in_place(bytes);
        }
        Err(error) => return Err(format!("Failed to create temporary file: {error}")),
    };
    if let Some(original) = &original {
        if !original.copy_access_to(&temp) {
            match folder.open_for_overwrite() {
                Ok(file) => {
                    drop(temp);
                    return overwrite(file, bytes);
                }
                // Reached only after the user agreed to replace a read-only
                // file (the caller asks first).
                Err(error) => original.restrict_access_of(&temp, &error)?,
            }
        }
    }

    temp.write_all(bytes)
        .map_err(|e| format!("Failed to write temporary file: {e}"))?;
    temp.as_file()
        .sync_all()
        .map_err(|e| format!("Failed to flush temporary file: {e}"))?;
    if let Some(original) = &original {
        original.copy_attributes_to(temp.as_file());
    }
    folder
        .publish(temp)
        .map_err(|e| format!("Failed to replace destination file: {e}"))?;
    folder
        .sync()
        .map_err(|e| format!("Failed to flush destination directory: {e}"))?;
    folder.sweep();
    Ok(())
}

/// The folder a document is saved in, held open from the check of its real
/// location until the save is done.
pub(crate) struct DocumentFolder {
    handle: File,
    path: PathBuf,
    /// The document's name in the folder.
    name: std::ffi::OsString,
}

impl DocumentFolder {
    pub(crate) fn open(document: &Path, allowed: impl Fn(&Path) -> bool) -> Result<Self, String> {
        let (Some(path), Some(name)) = (document.parent(), document.file_name()) else {
            return Err("Destination has no parent directory".to_string());
        };
        let handle =
            open_folder(path).map_err(|e| format!("Failed to open the file's folder: {e}"))?;
        let mut locations = real_locations(&handle);
        if locations.is_empty() {
            // This filesystem can't tell where an open folder is. Resolve the
            // path instead, and make sure it leads to the folder just opened.
            locations.extend(fs::canonicalize(path).ok().filter(|p| is_same(&handle, p)));
        }
        if !locations.iter().any(|folder| allowed(&folder.join(name))) {
            return Err(FOLDER_CHANGED.to_string());
        }
        Ok(DocumentFolder {
            handle,
            path: path.to_path_buf(),
            name: name.to_os_string(),
        })
    }

    /// The document as it is now, if it exists.
    pub(crate) fn original(&self) -> Result<Option<Original>, String> {
        let (file, metadata) = match self.open_existing(false) {
            Ok(file) => {
                let metadata = file.metadata();
                (Some(file), metadata)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            // It exists but can't be read, as when saving over it on purpose.
            Err(_) => (None, fs::symlink_metadata(self.path.join(&self.name))),
        };
        let metadata = metadata.map_err(|e| format!("Failed to inspect the file: {e}"))?;
        if !metadata.is_file() {
            return Err(NOT_A_FILE.to_string());
        }
        // Windows can't replace a file that is still open.
        #[cfg(not(unix))]
        drop(file);
        Ok(Some(Original {
            #[cfg(unix)]
            file,
            metadata,
            #[cfg(windows)]
            path: self.path.join(&self.name),
        }))
    }

    /// Creates an empty file for the new content. One that replaces a file is
    /// owner-only until it has been given the original's permissions.
    #[cfg(unix)]
    pub(crate) fn create_temp(&self, replaces: bool) -> io::Result<NamedTempFile> {
        let mode = if replaces { 0o600 } else { 0o666 };
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
        tempfile::Builder::new()
            .prefix(TEMP_WRITE_PREFIX)
            .make_in(&self.path, |path| {
                let name = path.file_name().unwrap_or_default();
                open_at(&self.handle, name, flags, mode)
            })
    }
    #[cfg(not(unix))]
    pub(crate) fn create_temp(&self, _replaces: bool) -> io::Result<NamedTempFile> {
        tempfile::Builder::new()
            .prefix(TEMP_WRITE_PREFIX)
            .tempfile_in(&self.path)
    }

    /// Renames the finished file over the document.
    #[cfg(unix)]
    pub(crate) fn publish(&self, temp: NamedTempFile) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let from = c_name(temp.path().file_name().unwrap_or_default())?;
        let to = c_name(&self.name)?;
        let folder = self.handle.as_raw_fd();
        // SAFETY: an open folder and two NUL-terminated names.
        if unsafe { libc::renameat(folder, from.as_ptr(), folder, to.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        // The temporary name is gone, so there is nothing left to clean up.
        let _ = temp.into_temp_path().keep();
        Ok(())
    }
    #[cfg(not(unix))]
    pub(crate) fn publish(&self, temp: NamedTempFile) -> io::Result<()> {
        // The open handle keeps the folder from being renamed or replaced.
        persist_with_retry(temp, &self.path.join(&self.name))
    }

    /// Makes the rename itself survive a power loss.
    #[cfg(unix)]
    pub(crate) fn sync(&self) -> io::Result<()> {
        match self.handle.sync_all() {
            // Opened without permission to list the folder; can't be flushed.
            Err(error) if error.raw_os_error() == Some(libc::EBADF) => Ok(()),
            result => result,
        }
    }
    #[cfg(not(unix))]
    pub(crate) fn sync(&self) -> io::Result<()> {
        Ok(())
    }

    pub(crate) fn sweep(&self) {
        sweep_stale_temp_files(&self.path);
    }

    /// Opens the document itself, never what a link in its place points to.
    #[cfg(unix)]
    fn open_existing(&self, writable: bool) -> io::Result<File> {
        let access = if writable {
            libc::O_RDWR
        } else {
            libc::O_RDONLY
        };
        // Opening a FIFO would otherwise wait for its other end.
        open_at(&self.handle, &self.name, access | libc::O_NONBLOCK, 0)
    }
    #[cfg(not(unix))]
    fn open_existing(&self, writable: bool) -> io::Result<File> {
        let path = self.path.join(&self.name);
        let file = fs::OpenOptions::new()
            .read(true)
            .write(writable)
            .open(&path)?;
        // A link in the document's place leads somewhere else.
        let folder = real_locations(&self.handle);
        let inside = real_locations(&file)
            .iter()
            .all(|file| folder.iter().any(|f| file.parent() == Some(f.as_path())));
        if !inside {
            return Err(io::Error::other(NOT_A_FILE));
        }
        Ok(file)
    }

    fn open_for_overwrite(&self) -> io::Result<File> {
        let mut attempt = 0;
        let file = loop {
            match self.open_existing(true) {
                // Another program is using the file; see persist_with_retry.
                Err(error) if cfg!(windows) && error.raw_os_error() == Some(32) && attempt < 5 => {
                    attempt += 1;
                    std::thread::sleep(std::time::Duration::from_millis(100 * attempt));
                }
                result => break result?,
            }
        };
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(NOT_A_FILE));
        }
        Ok(file)
    }

    /// Overwrites the document in place, which keeps its hard links, owner
    /// and access list. Not crash-atomic, so it is used only where replacing
    /// the file can't work or would change what it is.
    fn write_in_place(&self, bytes: &[u8]) -> Result<(), String> {
        let file = self
            .open_for_overwrite()
            .map_err(|e| format!("Failed to open the file for writing: {e}"))?;
        overwrite(file, bytes)
    }
}

/// Writes `bytes` over the whole file, and puts the old content back if that
/// fails.
fn overwrite(mut file: File, bytes: &[u8]) -> Result<(), String> {
    let mut original = Vec::new();
    file.read_to_end(&mut original)
        .map_err(|e| format!("Failed to read the file before saving: {e}"))?;
    let mut write = |content: &[u8]| {
        file.seek(SeekFrom::Start(0))?;
        file.set_len(0)?;
        file.write_all(content)?;
        file.sync_all()
    };
    if let Err(error) = write(bytes) {
        let _ = write(&original);
        return Err(format!("Failed to write the file: {error}"));
    }
    Ok(())
}

/// The file a save replaces.
pub(crate) struct Original {
    /// None when the user may not read it.
    #[cfg(unix)]
    file: Option<File>,
    metadata: fs::Metadata,
    #[cfg(windows)]
    path: PathBuf,
}

#[cfg(unix)]
impl Original {
    fn has_other_links(&self) -> bool {
        use std::os::unix::fs::MetadataExt;
        self.metadata.nlink() > 1
    }

    /// Gives `temp` the owner, group, permissions and access list of the
    /// original. False when it could end up readable by anyone else.
    pub(crate) fn copy_access_to(&self, temp: &NamedTempFile) -> bool {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        const KEEP: u32 = u32::MAX;
        let temp = temp.as_file();
        let (Some(original), Ok(current)) = (&self.file, temp.metadata()) else {
            return false;
        };
        let (uid, gid) = (self.metadata.uid(), self.metadata.gid());
        // SAFETY: an open file; -1 leaves the other id as it is.
        let change = |uid, gid| unsafe { libc::fchown(temp.as_raw_fd(), uid, gid) } == 0;
        if current.uid() != uid && !change(uid, KEEP) {
            return false;
        }
        let same_group = current.gid() == gid || change(KEEP, gid);
        let Ok(has_access_list) = copy_access_list(original, temp) else {
            return false;
        };
        let mode = self.metadata.mode() & 0o7777;
        // A file moved here from elsewhere can belong to a group the user is
        // not in. That makes no difference while the group may do exactly
        // what everyone else may.
        let group_matters = has_access_list || (mode >> 3) & 0o7 != mode & 0o7;
        if !same_group && group_matters {
            return false;
        }
        set_mode(temp, mode).is_ok() && temp.metadata().is_ok_and(|now| now.mode() & 0o7777 == mode)
    }

    /// For a replacement that can't get the original's owner or group: its
    /// new group may do no more than everyone else.
    pub(crate) fn restrict_access_of(
        &self,
        temp: &NamedTempFile,
        _reason: &io::Error,
    ) -> Result<(), String> {
        use std::os::unix::fs::MetadataExt;
        let mode = self.metadata.mode();
        let group = mode & 0o070 & ((mode & 0o007) << 3);
        remove_access_list(temp.as_file())
            .and_then(|_| set_mode(temp.as_file(), (mode & 0o707) | group))
            .map_err(|e| format!("Failed to preserve file permissions: {e}"))
    }

    /// macOS: carries Finder tags, quarantine and other custom metadata over.
    /// Best effort: a save must not fail because of them.
    #[cfg(target_os = "macos")]
    fn copy_attributes_to(&self, temp: &File) {
        use std::os::fd::AsRawFd;
        if let Some(original) = &self.file {
            // SAFETY: two open files; a null state is allowed by copyfile(3).
            unsafe {
                libc::fcopyfile(
                    original.as_raw_fd(),
                    temp.as_raw_fd(),
                    std::ptr::null_mut(),
                    libc::COPYFILE_XATTR,
                );
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    fn copy_attributes_to(&self, _temp: &File) {}
}

#[cfg(windows)]
impl Original {
    fn has_other_links(&self) -> bool {
        false
    }

    /// Windows gives the replacement the access list of its folder. True when
    /// that is what the original has as well; one with an access list of its
    /// own is overwritten in place, which keeps it.
    pub(crate) fn copy_access_to(&self, temp: &NamedTempFile) -> bool {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_ENCRYPTED: u32 = 0x4000;
        let encrypted =
            |metadata: &fs::Metadata| metadata.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED != 0;
        let Ok(metadata) = temp.as_file().metadata() else {
            return false;
        };
        if encrypted(&metadata) != encrypted(&self.metadata) {
            return false;
        }
        match (access_list(&self.path), access_list(temp.path())) {
            (Some(original), Some(new)) => access_rules(&original) == access_rules(&new),
            // A volume without access lists.
            (None, None) => true,
            _ => false,
        }
    }

    pub(crate) fn restrict_access_of(
        &self,
        _temp: &NamedTempFile,
        reason: &io::Error,
    ) -> Result<(), String> {
        Err(format!("Failed to write the file: {reason}"))
    }

    fn copy_attributes_to(&self, _temp: &File) {}
}

// ---------------------------------------------------------------------------
// Unix
// ---------------------------------------------------------------------------

#[cfg(unix)]
fn c_name(name: &OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
}

/// Opens `name` in `folder`, without following a link.
#[cfg(unix)]
fn open_at(folder: &File, name: &OsStr, flags: libc::c_int, mode: u32) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = c_name(name)?;
    let flags = flags | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    loop {
        // SAFETY: an open folder and a NUL-terminated name.
        let fd = unsafe { libc::openat(folder.as_raw_fd(), name.as_ptr(), flags, mode) };
        if fd >= 0 {
            // SAFETY: a new descriptor that nothing else owns.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

#[cfg(unix)]
fn open_folder(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const REACH_ONLY: libc::c_int = libc::O_PATH;
    #[cfg(target_os = "macos")]
    const REACH_ONLY: libc::c_int = libc::O_SEARCH;
    #[cfg(not(any(target_os = "linux", target_os = "android", target_os = "macos")))]
    const REACH_ONLY: libc::c_int = 0;
    let open = |flags| {
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | flags)
            .open(path)
    };
    match open(0) {
        // A folder the user may not list can still hold a file they may edit.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => open(REACH_ONLY),
        result => result,
    }
}

#[cfg(unix)]
fn is_same(handle: &File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (handle.metadata(), fs::metadata(path)) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

#[cfg(unix)]
fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode))
}

/// Where an open folder really is, in every spelling a grant can have. The
/// system volume and the user's data are two volumes shown as one, so
/// `/Users/me` is also `/System/Volumes/Data/Users/me`.
#[cfg(target_os = "macos")]
fn real_locations(folder: &File) -> Vec<PathBuf> {
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;
    [libc::F_GETPATH, libc::F_GETPATH_NOFIRMLINK]
        .into_iter()
        .filter_map(|command| {
            let mut buffer = [0u8; libc::PATH_MAX as usize];
            // SAFETY: F_GETPATH writes at most PATH_MAX bytes, NUL included.
            if unsafe { libc::fcntl(folder.as_raw_fd(), command, buffer.as_mut_ptr()) } < 0 {
                return None;
            }
            let length = buffer.iter().position(|&byte| byte == 0)?;
            Some(PathBuf::from(OsStr::from_bytes(&buffer[..length])))
        })
        .collect()
}
#[cfg(any(target_os = "linux", target_os = "android"))]
fn real_locations(folder: &File) -> Vec<PathBuf> {
    use std::os::fd::AsRawFd;
    fs::read_link(format!("/proc/self/fd/{}", folder.as_raw_fd()))
        .into_iter()
        .collect()
}
#[cfg(not(any(
    windows,
    target_os = "macos",
    target_os = "linux",
    target_os = "android"
)))]
fn real_locations(_folder: &File) -> Vec<PathBuf> {
    Vec::new()
}

#[cfg(target_os = "macos")]
mod access_list {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    const ACL_TYPE_EXTENDED: libc::c_int = 0x100;
    extern "C" {
        fn acl_get_fd_np(fd: libc::c_int, kind: libc::c_int) -> *mut c_void;
        fn acl_set_fd_np(fd: libc::c_int, acl: *mut c_void, kind: libc::c_int) -> libc::c_int;
        fn acl_init(count: libc::c_int) -> *mut c_void;
        fn acl_free(object: *mut c_void) -> libc::c_int;
    }

    struct AccessList(*mut c_void);
    impl Drop for AccessList {
        fn drop(&mut self) {
            // SAFETY: allocated by acl_get_fd_np or acl_init, freed once.
            unsafe { acl_free(self.0) };
        }
    }

    fn read(file: &File) -> io::Result<Option<AccessList>> {
        // SAFETY: an open file. Null means none, or an error.
        let list = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
        if !list.is_null() {
            return Ok(Some(AccessList(list)));
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::ENOENT | libc::ENOTSUP | libc::EOPNOTSUPP) => Ok(None),
            _ => Err(error),
        }
    }

    fn write(file: &File, list: &AccessList) -> io::Result<()> {
        // SAFETY: an open file and a valid list.
        if unsafe { acl_set_fd_np(file.as_raw_fd(), list.0, ACL_TYPE_EXTENDED) } == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Copies the access list, and returns whether there is one.
    pub(super) fn copy_access_list(from: &File, to: &File) -> io::Result<bool> {
        match read(from)? {
            Some(list) => write(to, &list).map(|_| true),
            None => remove_access_list(to).map(|_| false),
        }
    }

    /// A new file can have inherited one from its folder.
    pub(super) fn remove_access_list(file: &File) -> io::Result<()> {
        if read(file)?.is_none() {
            return Ok(());
        }
        // SAFETY: no preconditions; null when out of memory.
        let empty = unsafe { acl_init(1) };
        if empty.is_null() {
            return Err(io::Error::last_os_error());
        }
        write(file, &AccessList(empty))
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod access_list {
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;

    const NAME: &std::ffi::CStr = c"system.posix_acl_access";

    fn is_absent(error: &io::Error) -> bool {
        matches!(
            error.raw_os_error(),
            Some(libc::ENODATA | libc::EOPNOTSUPP | libc::ENOSYS)
        )
    }

    fn read(file: &File) -> io::Result<Option<Vec<u8>>> {
        // The largest value an extended attribute can have.
        let mut value = vec![0u8; 65_536];
        // SAFETY: an open file and a buffer of the given size.
        let length = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                NAME.as_ptr(),
                value.as_mut_ptr().cast(),
                value.len(),
            )
        };
        if let Ok(length) = usize::try_from(length) {
            value.truncate(length);
            return Ok(Some(value));
        }
        let error = io::Error::last_os_error();
        if is_absent(&error) {
            Ok(None)
        } else {
            Err(error)
        }
    }

    /// Copies the access list, and returns whether there is one.
    pub(super) fn copy_access_list(from: &File, to: &File) -> io::Result<bool> {
        let Some(list) = read(from)? else {
            return remove_access_list(to).map(|_| false);
        };
        // SAFETY: an open file and a buffer of the given size.
        let result = unsafe {
            libc::fsetxattr(
                to.as_raw_fd(),
                NAME.as_ptr(),
                list.as_ptr().cast(),
                list.len(),
                0,
            )
        };
        if result == 0 {
            Ok(true)
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// A new file can have inherited one from its folder.
    pub(super) fn remove_access_list(file: &File) -> io::Result<()> {
        // SAFETY: an open file and a NUL-terminated name.
        if unsafe { libc::fremovexattr(file.as_raw_fd(), NAME.as_ptr()) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if is_absent(&error) {
            Ok(())
        } else {
            Err(error)
        }
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "linux", target_os = "android"))
))]
mod access_list {
    use std::fs::File;
    use std::io;

    pub(super) fn copy_access_list(_from: &File, _to: &File) -> io::Result<bool> {
        Ok(false)
    }
    pub(super) fn remove_access_list(_file: &File) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
use access_list::{copy_access_list, remove_access_list};

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// While this handle is open Windows does not let the folder be renamed or
/// deleted: it is opened without sharing either.
#[cfg(windows)]
fn open_folder(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    fs::OpenOptions::new()
        .read(true)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .or_else(|_| {
            // The user may not list it, or another program has it open in a
            // way that rules this out.
            fs::OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)
        })
}

#[cfg(windows)]
fn is_same(_handle: &File, _path: &Path) -> bool {
    true
}

/// Where an open file or folder really is.
#[cfg(windows)]
fn real_locations(file: &File) -> Vec<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;
    let mut buffer = vec![0u16; 1024];
    loop {
        // SAFETY: an open handle and a buffer of the given size.
        let length = unsafe {
            GetFinalPathNameByHandleW(
                file.as_raw_handle() as _,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                0,
            )
        } as usize;
        if length == 0 {
            return Vec::new();
        }
        if length < buffer.len() {
            let path = std::ffi::OsString::from_wide(&buffer[..length]);
            return vec![crate::strip_unc_prefix(PathBuf::from(path))];
        }
        buffer.resize(length + 1, 0);
    }
}

/// The file's security descriptor, with only its access list filled in.
#[cfg(windows)]
fn access_list(path: &Path) -> Option<Vec<u8>> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Security::{GetFileSecurityW, DACL_SECURITY_INFORMATION};
    let path: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut buffer: Vec<u8> = Vec::new();
    // The first call reports the size that is needed.
    for _ in 0..3 {
        let mut needed = 0u32;
        // SAFETY: a NUL-terminated path and a buffer of the given size.
        let ok = unsafe {
            GetFileSecurityW(
                path.as_ptr(),
                DACL_SECURITY_INFORMATION,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut needed,
            )
        };
        if ok != 0 {
            return Some(buffer);
        }
        if needed as usize <= buffer.len() {
            return None;
        }
        buffer.resize(needed as usize, 0);
    }
    None
}

/// What a self-relative security descriptor allows: whether it is cut off
/// from its folder's rules, and its rules (none: everyone may do anything).
/// The unused space a list can end with is left out. None when malformed.
#[cfg_attr(not(windows), allow(dead_code))]
fn access_rules(descriptor: &[u8]) -> Option<(bool, Option<&[u8]>)> {
    const SE_DACL_PRESENT: u16 = 0x0004;
    const SE_DACL_PROTECTED: u16 = 0x1000;
    let number = |at: usize| Some(u16::from_le_bytes(*descriptor.get(at..)?.first_chunk()?));
    let control = number(2)?;
    let offset = u32::from_le_bytes(*descriptor.get(16..)?.first_chunk()?) as usize;
    let protected = control & SE_DACL_PROTECTED != 0;
    if control & SE_DACL_PRESENT == 0 || offset == 0 {
        return Some((protected, None));
    }
    let start = offset.checked_add(8)?;
    let mut end = start;
    for _ in 0..number(offset.checked_add(4)?)? {
        let size = number(end.checked_add(2)?)? as usize;
        end = end.checked_add(size)?;
    }
    Some((protected, Some(descriptor.get(start..end)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A document in a folder with its real path.
    fn document(content: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("temp directory");
        let folder = fs::canonicalize(directory.path()).unwrap().join("docs");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("document.txt");
        fs::write(&path, content).unwrap();
        (directory, path)
    }

    fn save(path: &Path, bytes: &[u8]) -> Result<(), String> {
        save_document(path, bytes, |real| {
            real == crate::strip_unc_prefix(path.into())
        })
    }

    fn leftovers(folder: &Path) -> usize {
        fs::read_dir(folder)
            .unwrap()
            .flatten()
            .filter(|entry| {
                let name = entry.file_name();
                name.to_string_lossy().starts_with(TEMP_WRITE_PREFIX)
            })
            .count()
    }

    #[test]
    fn creates_and_replaces_documents() {
        let (_directory, path) = document(b"old and longer");
        save(&path, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let new = path.with_file_name("new.txt");
        save(&new, b"text").unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"text");
        assert_eq!(leftovers(path.parent().unwrap()), 0);
    }

    #[test]
    fn overwriting_in_place_shortens_the_file() {
        let (_directory, path) = document(b"old and longer");
        let folder = DocumentFolder::open(&path, |_| true).unwrap();
        folder.write_in_place(b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn refuses_a_folder_that_is_somewhere_else() {
        let (_directory, path) = document(b"old");
        let error = save_document(&path, b"new", |_| false).unwrap_err();
        assert_eq!(error, FOLDER_CHANGED);
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(leftovers(path.parent().unwrap()), 0);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_swapped_for_a_link_gets_nothing() {
        use std::os::unix::fs::symlink;
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        let elsewhere = folder.with_file_name("elsewhere");
        let moved = folder.with_file_name("moved");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("document.txt"), b"theirs").unwrap();
        let swap = || {
            fs::rename(folder, &moved).unwrap();
            symlink(&elsewhere, folder).unwrap();
        };

        // Swapped while the save is running: it stays in the real folder.
        let open = DocumentFolder::open(&path, |real| real == path).unwrap();
        swap();
        let mut temp = open.create_temp(true).unwrap();
        temp.write_all(b"new").unwrap();
        open.publish(temp).unwrap();
        assert_eq!(fs::read(moved.join("document.txt")).unwrap(), b"new");
        open.write_in_place(b"in place").unwrap();
        assert_eq!(fs::read(moved.join("document.txt")).unwrap(), b"in place");

        // Swapped before it starts: refused.
        assert_eq!(save(&path, b"new").unwrap_err(), FOLDER_CHANGED);

        assert_eq!(fs::read(elsewhere.join("document.txt")).unwrap(), b"theirs");
        assert_eq!(leftovers(&elsewhere), 0);
        assert_eq!(leftovers(&moved), 0);
    }

    #[cfg(unix)]
    #[test]
    fn links_and_pipes_in_the_documents_place_are_refused() {
        use std::os::unix::ffi::OsStrExt;
        let (_directory, path) = document(b"theirs");
        let link = path.with_file_name("link.txt");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(save(&link, b"new").is_err());
        let open = DocumentFolder::open(&link, |_| true).unwrap();
        assert!(open.write_in_place(b"new").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"theirs");

        let pipe = path.with_file_name("pipe.txt");
        let name = std::ffi::CString::new(pipe.as_os_str().as_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert_eq!(save(&pipe, b"new").unwrap_err(), NOT_A_FILE);
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_listed_still_saves() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        let set = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();
        // May be entered and changed, but not listed; then only entered.
        for (mode, text) in [(0o300, b"one"), (0o100, b"two")] {
            set(mode);
            let result = save(&path, text);
            let read = fs::read(&path);
            set(0o700);
            result.unwrap();
            assert_eq!(read.unwrap(), text);
        }
    }

    #[cfg(unix)]
    #[test]
    fn keeps_the_group_and_permissions() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (_directory, path) = document(b"old");
        let mut groups = [0 as libc::gid_t; 64];
        // SAFETY: a buffer of the given size.
        let count = unsafe { libc::getgroups(64, groups.as_mut_ptr()) };
        let own = fs::metadata(&path).unwrap().gid();
        let groups = &groups[..count.max(0) as usize];
        // Needs a user who is in more than one group.
        let Some(other) = groups.iter().copied().find(|&group| group != own) else {
            return;
        };
        std::os::unix::fs::chown(&path, None, Some(other)).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        save(&path, b"new").unwrap();
        let saved = fs::metadata(&path).unwrap();
        assert_eq!(saved.gid(), other);
        assert_eq!(saved.mode() & 0o7777, 0o640);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    /// Files made in /tmp belong to the group "wheel", which users are not
    /// in, and keep it when they are moved.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_group_that_cannot_be_kept_gains_nothing() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (_directory, path) = document(b"");
        let made_in_tmp = tempfile::NamedTempFile::new_in("/tmp").unwrap();
        if fs::rename(made_in_tmp.path(), &path).is_err() {
            return;
        }
        let group = fs::metadata(&path).unwrap().gid();
        if std::os::unix::fs::chown(&path, None, Some(group)).is_ok() {
            // Running as a user who can keep it.
            return;
        }
        let set = |mode| fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();

        // The group may read it and others may not: overwritten in place.
        set(0o640);
        let before = fs::metadata(&path).unwrap();
        save(&path, b"private").unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_eq!((after.ino(), after.gid()), (before.ino(), group));
        assert_eq!(after.mode() & 0o777, 0o640);

        // The group is no different from everyone else: replaced as usual.
        set(0o644);
        save(&path, b"public").unwrap();
        let after = fs::metadata(&path).unwrap();
        assert_ne!(after.ino(), before.ino());
        assert_eq!(after.mode() & 0o777, 0o644);
        assert_eq!(fs::read(&path).unwrap(), b"public");
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_without_the_group_is_restricted() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        for (mode, expected) in [
            (0o640, 0o600),
            (0o664, 0o644),
            (0o604, 0o604),
            (0o444, 0o444),
        ] {
            let (_directory, path) = document(b"old");
            fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
            let folder = DocumentFolder::open(&path, |_| true).unwrap();
            let original = folder.original().unwrap().unwrap();
            let temp = folder.create_temp(true).unwrap();
            assert_eq!(temp.as_file().metadata().unwrap().mode() & 0o777, 0o600);
            let reason = io::Error::from(ErrorKind::PermissionDenied);
            original.restrict_access_of(&temp, &reason).unwrap();
            assert_eq!(temp.as_file().metadata().unwrap().mode() & 0o777, expected);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keeps_the_access_list() {
        fn chmod(arguments: &[&str], path: &Path) {
            let status = std::process::Command::new("/bin/chmod")
                .args(arguments)
                .arg(path)
                .status();
            assert!(status.unwrap().success());
        }
        fn rules(path: &Path) -> Vec<String> {
            let output = std::process::Command::new("/bin/ls")
                .arg("-led")
                .arg(path)
                .output()
                .unwrap();
            let listing = String::from_utf8(output.stdout).unwrap();
            listing.lines().skip(1).map(str::to_string).collect()
        }
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        chmod(&["+a", "group:everyone deny read"], &path);
        // The user can't read the file either, so the text can't be checked.
        chmod(&["-N"], &path);
        chmod(&["+a", "user:nobody allow read"], &path);
        let before = rules(&path);
        assert_eq!(before.len(), 1);
        save(&path, b"new").unwrap();
        assert_eq!(rules(&path), before);

        // A rule the folder hands to new files does not reach a file that
        // didn't have it.
        chmod(&["-N"], &path);
        chmod(&["+a", "group:everyone allow read,file_inherit"], folder);
        save(&path, b"newer").unwrap();
        assert_eq!(rules(&path), Vec::<String>::new());
        assert_eq!(fs::read(&path).unwrap(), b"newer");
        let new = path.with_file_name("new.txt");
        save(&new, b"text").unwrap();
        assert_eq!(rules(&new).len(), 1, "a new file follows its folder");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn keeps_the_access_list() {
        use std::os::unix::ffi::OsStrExt;
        const ACCESS: &std::ffi::CStr = c"system.posix_acl_access";
        const DEFAULT: &std::ffi::CStr = c"system.posix_acl_default";
        // Owner rw, user 65534 r, group nothing, mask r, others nothing.
        let mut list = 2u32.to_le_bytes().to_vec();
        for (tag, access, id) in [
            (1u16, 6u16, u32::MAX),
            (2, 4, 65_534),
            (4, 0, u32::MAX),
            (16, 4, u32::MAX),
            (32, 0, u32::MAX),
        ] {
            list.extend(tag.to_le_bytes());
            list.extend(access.to_le_bytes());
            list.extend(id.to_le_bytes());
        }
        let name = |path: &Path| std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let set = |path: &Path, kind: &std::ffi::CStr| unsafe {
            let value = list.as_ptr().cast();
            libc::setxattr(name(path).as_ptr(), kind.as_ptr(), value, list.len(), 0) == 0
        };
        let get = |path: &Path| {
            let mut value = vec![0u8; 256];
            let (buffer, size) = (value.as_mut_ptr().cast(), value.len());
            let length =
                unsafe { libc::getxattr(name(path).as_ptr(), ACCESS.as_ptr(), buffer, size) };
            usize::try_from(length).ok().map(|length| {
                value.truncate(length);
                value
            })
        };
        let (_directory, path) = document(b"old");
        if !set(&path, ACCESS) {
            // The temporary folder is on a filesystem without access lists.
            return;
        }
        assert_eq!(get(&path).as_ref(), Some(&list));
        save(&path, b"new").unwrap();
        assert_eq!(get(&path).as_ref(), Some(&list));
        assert_eq!(fs::read(&path).unwrap(), b"new");

        // A list the folder hands to new files does not reach a file that
        // didn't have it.
        let plain = path.with_file_name("plain.txt");
        fs::write(&plain, b"old").unwrap();
        assert!(set(path.parent().unwrap(), DEFAULT));
        save(&plain, b"new").unwrap();
        assert_eq!(get(&plain), None);
        let new = path.with_file_name("new.txt");
        save(&new, b"text").unwrap();
        assert!(get(&new).is_some(), "a new file follows its folder");
    }

    #[test]
    fn compares_what_windows_access_lists_allow() {
        let rule = |kind: u8, account: u8| [kind, 0, 8, 0, account, 0, 0, 0];
        let descriptor = |control: u16, rules: &[[u8; 8]], unused: usize| {
            let mut bytes = vec![1, 0];
            bytes.extend(control.to_le_bytes());
            bytes.extend([0; 12]);
            bytes.extend(20u32.to_le_bytes());
            let size = (8 + rules.len() * 8 + unused) as u16;
            bytes.extend([2, 0]);
            bytes.extend(size.to_le_bytes());
            bytes.extend((rules.len() as u16).to_le_bytes());
            bytes.extend([0, 0]);
            bytes.extend(rules.concat());
            bytes.extend(vec![0xAA; unused]);
            bytes
        };
        let (present, protected) = (0x8004, 0x9004);
        let plain = descriptor(present, &[rule(0, 1), rule(0, 2)], 0);
        let same = |other: &[u8]| access_rules(&plain).unwrap() == access_rules(other).unwrap();
        assert!(same(&descriptor(present, &[rule(0, 1), rule(0, 2)], 16)));
        assert!(!same(&descriptor(present, &[rule(0, 1)], 0)));
        assert!(!same(&descriptor(present, &[rule(0, 1), rule(0, 3)], 0)));
        assert!(!same(&descriptor(present, &[rule(1, 1), rule(0, 2)], 0)));
        assert!(!same(&descriptor(protected, &[rule(0, 1), rule(0, 2)], 0)));
        // An empty list allows nothing, a missing one allows everything.
        let empty = descriptor(present, &[], 0);
        let mut missing = empty.clone();
        missing[16] = 0;
        assert_eq!(access_rules(&empty), Some((false, Some(&[][..]))));
        assert_eq!(access_rules(&missing), Some((false, None)));
        for length in 0..plain.len() {
            assert_eq!(access_rules(&plain[..length]), None);
        }
    }
}
