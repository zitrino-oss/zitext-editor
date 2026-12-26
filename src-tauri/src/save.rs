//! Saving a document without changing who can read it or where it ends up.
//!
//! A save writes a new file beside the document and renames it over the
//! original, so a crash never leaves half a document. That has two risks:
//!
//! - The new file starts out with an owner, group and access list of its own.
//!   It is given the original's before any text is written to it. Where that
//!   is not possible, the original is overwritten in place instead, after its
//!   text has been copied to a file of its own.
//! - Somebody else who can write to a parent folder could swap the folder for
//!   a link while the save is running. The folder is therefore opened once,
//!   its real location is checked, and every later step uses that handle.

#[cfg(not(unix))]
use crate::persist_with_retry;
use crate::{sweep_stale_temp_files, TEMP_WRITE_PREFIX};
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Seek, Write};
use std::path::{Path, PathBuf};
#[cfg(not(unix))]
use tempfile::NamedTempFile;

const FOLDER_CHANGED: &str = "The folder this file is in was moved or replaced, so nothing was \
     saved there. Open the file again, or use Save As.";
const NOT_A_FILE: &str = "Only regular files can be saved or renamed.";
pub(crate) const FILE_CHANGED: &str = "ZITEXT_FILE_CONFLICT: file changed on disk since it was \
     opened. Reload or review the external change before saving.";

/// In the name of a copy of a document's old text (see `overwrite`), followed
/// by 6 random characters. The sweep of temporary files leaves these alone,
/// and so does every later save: a copy that an interrupted save left can hold
/// the only whole version of the text, whatever has been typed and saved since.
const COPY_MARK: &str = ".zitext-backup-";

/// What tells one file from another, whatever its name: volume and number.
type FileId = (u64, u64);

/// The file whose text was compared before a save. Kept open on Unix, where
/// the number of a deleted file can be given to a new one right away.
pub(crate) struct CheckedFile {
    id: Option<FileId>,
    #[cfg(unix)]
    _open: File,
}

impl From<File> for CheckedFile {
    fn from(file: File) -> Self {
        CheckedFile {
            id: identity(&file),
            #[cfg(unix)]
            _open: file,
        }
    }
}

/// Replaces the document at `path`, or creates it. `allowed` is asked about
/// the document's real location, once the folder can no longer be swapped.
/// `checked` is the file the caller compared; no other one is replaced.
pub(crate) fn save_document(
    path: &Path,
    bytes: &[u8],
    checked: Option<&CheckedFile>,
    allowed: impl Fn(&Path) -> bool,
) -> Result<(), String> {
    let folder = DocumentFolder::open(path, allowed)?;
    let original = folder.original()?;
    if let Some(checked) = checked {
        if original.as_ref().is_none_or(|found| found.id != checked.id) {
            return Err(FILE_CHANGED.to_string());
        }
    }
    folder.replace(original.as_ref(), bytes)
}

/// The folder a document is saved in, held open from the check of its real
/// location until the save is done.
pub(crate) struct DocumentFolder {
    handle: File,
    path: PathBuf,
    /// The document's name in the folder.
    name: std::ffi::OsString,
    /// Where the document really is, as it was allowed.
    location: PathBuf,
}

impl DocumentFolder {
    pub(crate) fn open(document: &Path, allowed: impl Fn(&Path) -> bool) -> Result<Self, String> {
        let (Some(path), Some(name)) = (document.parent(), document.file_name()) else {
            return Err("Destination has no parent directory".to_string());
        };
        let handle =
            open_folder(path).map_err(|e| format!("Failed to open the file's folder: {e}"))?;
        let location = allowed_location(real_locations(&handle), &handle, path, |folder| {
            allowed(&folder.join(name))
        })
        .ok_or_else(|| FOLDER_CHANGED.to_string())?
        .join(name);
        Ok(DocumentFolder {
            handle,
            path: path.to_path_buf(),
            name: name.to_os_string(),
            location,
        })
    }

    /// The document as it is now, if it exists.
    #[cfg(unix)]
    pub(crate) fn original(&self) -> Result<Option<Original>, String> {
        let inspected = |e| format!("Failed to inspect the file: {e}");
        let (file, status) = match self.open_existing(false) {
            Ok(file) => {
                let status = status_of(&file).map_err(inspected)?;
                (Some(file), status)
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                let status = status_at(&self.handle, &self.name).map_err(inspected)?;
                // It exists but can't be read, as when saving over it on
                // purpose. Any other reason may be gone in a moment.
                if status.regular && error.kind() != ErrorKind::PermissionDenied {
                    return Err(format!("Failed to open the file: {error}"));
                }
                (None, status)
            }
        };
        if !status.regular {
            return Err(NOT_A_FILE.to_string());
        }
        Ok(Some(Original {
            id: Some(status.id),
            file,
            status,
        }))
    }
    #[cfg(not(unix))]
    pub(crate) fn original(&self) -> Result<Option<Original>, String> {
        let path = self.path.join(&self.name);
        let (id, metadata) = match self.open_existing(false) {
            // Closed again here: Windows can't replace a file that is open.
            Ok(file) => (identity(&file), file.metadata()),
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            // It exists but can't be read, as when saving over it on purpose.
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                (None, fs::symlink_metadata(&path))
            }
            Err(error) => return Err(format!("Failed to open the file: {error}")),
        };
        let metadata = metadata.map_err(|e| format!("Failed to inspect the file: {e}"))?;
        if !metadata.is_file() {
            return Err(NOT_A_FILE.to_string());
        }
        Ok(Some(Original {
            id,
            #[cfg(windows)]
            metadata,
            #[cfg(windows)]
            path,
        }))
    }

    /// Creates an empty file for the new content. One that replaces a file is
    /// owner-only until it has been given the original's permissions.
    #[cfg(unix)]
    pub(crate) fn create_temp(&self, replaces: bool) -> io::Result<TempFile> {
        if replaces {
            create_private(&self.handle, &self.path, TEMP_WRITE_PREFIX)
        } else {
            create_in(&self.handle, &self.path, TEMP_WRITE_PREFIX, 0o666)
        }
    }
    /// The same where no other file may be made beside the document: in the
    /// macOS sandbox the user's choice in the Save panel counts for that one
    /// file. A new document is then written under its own name at once, the
    /// content for an existing one in the app's folder.
    #[cfg(unix)]
    pub(crate) fn create_temp_or_document(&self, replaces: bool) -> io::Result<TempFile> {
        match self.create_temp(replaces) {
            Err(error) if error.kind() == ErrorKind::PermissionDenied => match replaces {
                true => self.create_temp_in_app_folder().map_err(|_| error),
                false => self.create_document(),
            },
            result => result,
        }
    }
    #[cfg(not(unix))]
    pub(crate) fn create_temp_or_document(&self, replaces: bool) -> io::Result<TempFile> {
        self.create_temp(replaces)
    }

    /// Creates the document itself, never over an existing file. Unless it is
    /// published, it is deleted again like any other temporary file.
    #[cfg(unix)]
    fn create_document(&self) -> io::Result<TempFile> {
        let folder = self.handle.try_clone()?;
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
        Ok(TempFile {
            file: open_at(&self.handle, &self.name, flags, 0o666)?,
            folder,
            path: self.path.join(&self.name),
            is_document: true,
            done: false,
        })
    }

    #[cfg(unix)]
    fn create_temp_in_app_folder(&self) -> io::Result<TempFile> {
        let copies = self.copies_in_app_folder()?;
        sweep_stale_temp_files(&copies.path);
        create_private(&copies.handle, &copies.path, TEMP_WRITE_PREFIX)
    }

    #[cfg(not(unix))]
    pub(crate) fn create_temp(&self, _replaces: bool) -> io::Result<TempFile> {
        let temp = create_private(&self.path, TEMP_WRITE_PREFIX)?;
        // It was created by path. While it is open its folder can't be
        // renamed, so a file that is in the right place now stays there.
        if !self.holds(temp.as_file()) {
            return Err(io::Error::other(FOLDER_CHANGED));
        }
        Ok(temp)
    }

    /// Writes `bytes` as the document's new content.
    fn replace(&self, original: Option<&Original>, bytes: &[u8]) -> Result<(), String> {
        // Replacing a file with several hard links would detach this name
        // from the others, which would keep the old text.
        let in_place =
            |original: &&Original| original.has_other_links() || self.keeps_what_is_made();
        if let Some(original) = original.filter(in_place) {
            return self.write_in_place(original, bytes);
        }
        let mut temp = match (self.create_temp(original.is_some()), original) {
            (Ok(temp), _) => temp,
            // The folder does not allow new files, but the document itself may
            // still be writable (shared folders with per-file permissions).
            (Err(error), Some(original)) if error.kind() == ErrorKind::PermissionDenied => {
                match self.open_for_overwrite() {
                    Ok(file) => return self.overwrite(original, file, bytes),
                    // A read-only file the user agreed to replace. The macOS
                    // sandbox lets a file from elsewhere take its place.
                    #[cfg(unix)]
                    Err(refused) if refused.kind() == ErrorKind::PermissionDenied => self
                        .create_temp_in_app_folder()
                        .map_err(|_| not_writable(&refused))?,
                    Err(error) => return Err(not_writable(&error)),
                }
            }
            #[cfg(unix)]
            (Err(error), None) if error.kind() == ErrorKind::PermissionDenied => {
                self.create_document().map_err(|error| match error.kind() {
                    ErrorKind::AlreadyExists => FILE_CHANGED.to_string(),
                    _ => format!("Failed to create the file: {error}"),
                })?
            }
            (Err(error), _) => return Err(format!("Failed to create temporary file: {error}")),
        };
        if let Some(original) = original {
            if !original.copy_access_to(&temp) {
                match self.open_for_overwrite() {
                    Ok(file) => {
                        drop(temp);
                        return self.overwrite(original, file, bytes);
                    }
                    // Reached only after the user agreed to replace a
                    // read-only file (the caller asks first).
                    Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                        original.restrict_access_of(&temp, &error)?;
                    }
                    Err(error) => return Err(not_writable(&error)),
                }
            }
        }

        temp.write_all(bytes)
            .map_err(|e| format!("Failed to write temporary file: {e}"))?;
        temp.as_file()
            .sync_all()
            .map_err(|e| format!("Failed to flush temporary file: {e}"))?;
        if let Some(original) = original {
            original.copy_attributes_to(temp.as_file());
        }
        // Writing took a while. Another program may have saved the document
        // meanwhile, and its version was never compared with anything.
        #[cfg(unix)]
        {
            let expected = match temp.is_document {
                true => identity(temp.as_file()),
                false => original.and_then(|original| original.id),
            };
            if status_at(&self.handle, &self.name).ok().map(|now| now.id) != expected {
                return Err(FILE_CHANGED.to_string());
            }
        }
        if let Err(error) = self.publish(temp) {
            // The document may be writable where replacing it is not allowed
            // (an access list that forbids deleting it, a file that is a
            // mount point, a program that has it open). After any other
            // failure it is better left as it is.
            return match original {
                Some(original) if replacing_is_refused(&error) => {
                    self.write_in_place(original, bytes)
                }
                _ => Err(cant_replace(&error)),
            };
        }
        self.sync()
            .map_err(|e| format!("Failed to flush destination directory: {e}"))?;
        self.sweep();
        Ok(())
    }

    /// Renames the finished file over the document.
    #[cfg(unix)]
    pub(crate) fn publish(&self, mut temp: TempFile) -> io::Result<()> {
        self.put_in_place(&mut temp)
    }
    #[cfg(unix)]
    fn put_in_place(&self, temp: &mut TempFile) -> io::Result<()> {
        if !temp.is_document {
            let from = temp.path.file_name().unwrap_or_default();
            rename_at(&temp.folder, from, &self.handle, &self.name)?;
        } else if !temp.has_its_name()? {
            return Err(io::Error::other("another program has replaced it"));
        }
        // The temporary name is gone, so there is nothing left to clean up.
        temp.done = true;
        Ok(())
    }

    /// The same for a file from `create_temp_or_document`. One that was made
    /// in the app's folder can be on another volume, or not be allowed to take
    /// the document's place. Its content then goes over the old one.
    #[cfg(unix)]
    pub(crate) fn publish_or_copy(
        &self,
        original: Option<&Original>,
        mut temp: TempFile,
    ) -> Result<(), String> {
        let Err(error) = self.put_in_place(&mut temp) else {
            return Ok(());
        };
        match original {
            Some(original) if temp.path.parent() != Some(&self.path) => {
                let file = self.open_for_overwrite().map_err(|e| not_writable(&e))?;
                let mut content = temp.as_file();
                content
                    .rewind()
                    .map_err(|e| format!("Failed to read the finished file: {e}"))?;
                self.overwrite_using(replace_content, original, file, &mut content)
            }
            _ => Err(cant_replace(&error)),
        }
    }
    #[cfg(not(unix))]
    pub(crate) fn publish_or_copy(
        &self,
        _original: Option<&Original>,
        temp: TempFile,
    ) -> Result<(), String> {
        self.publish(temp).map_err(|e| cant_replace(&e))
    }

    #[cfg(not(unix))]
    pub(crate) fn publish(&self, temp: TempFile) -> io::Result<()> {
        // The open handle keeps the folder from being renamed or replaced.
        persist_with_retry(temp.file, &self.path.join(&self.name))
    }

    /// Makes the rename itself survive a power loss.
    pub(crate) fn sync(&self) -> io::Result<()> {
        sync_folder(&self.handle)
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
        let flags = access | libc::O_NONBLOCK;
        when_free(|| open_at(&self.handle, &self.name, flags, 0))
    }
    #[cfg(not(unix))]
    fn open_existing(&self, writable: bool) -> io::Result<File> {
        let path = self.path.join(&self.name);
        let file = when_free(|| {
            fs::OpenOptions::new()
                .read(true)
                .write(writable)
                .open(&path)
        })?;
        // A link in the document's place leads somewhere else.
        if !self.holds(&file) {
            return Err(io::Error::other(NOT_A_FILE));
        }
        Ok(file)
    }

    /// True when `file` really is in this folder, whatever path led to it.
    #[cfg(not(unix))]
    fn holds(&self, file: &File) -> bool {
        lies_in(&real_locations(file), &real_locations(&self.handle))
    }

    fn open_for_overwrite(&self) -> io::Result<File> {
        let file = self.open_existing(true)?;
        if !file.metadata()?.is_file() {
            return Err(io::Error::other(NOT_A_FILE));
        }
        Ok(file)
    }

    /// Overwrites the document in place, which keeps its hard links, owner
    /// and access list. Not crash-atomic, so it is used only where replacing
    /// the file can't work or would change what it is.
    fn write_in_place(&self, original: &Original, bytes: &[u8]) -> Result<(), String> {
        let file = self.open_for_overwrite().map_err(|e| not_writable(&e))?;
        self.overwrite(original, file, bytes)
    }

    fn overwrite(&self, original: &Original, file: File, bytes: &[u8]) -> Result<(), String> {
        self.overwrite_using(replace_content, original, file, &mut &bytes[..])
    }

    /// Writes `content` over the whole of `file`. A copy of the old text is on
    /// disk before anything is changed. It is removed when the new text is
    /// written or the old text is back, and stays otherwise.
    fn overwrite_using(
        &self,
        write: impl Fn(&mut File, &mut dyn Read) -> io::Result<()>,
        original: &Original,
        mut file: File,
        content: &mut dyn Read,
    ) -> Result<(), String> {
        // Another file may have taken the name since the save began.
        if identity(&file) != original.id {
            return Err(FILE_CHANGED.to_string());
        }
        let copy = self.copy_text_of(&mut file).map_err(|e| {
            format!("Couldn't keep a copy of the file's old text, so nothing was changed: {e}")
        })?;
        let Err(error) = write(&mut file, content) else {
            // Another program may have put its own file in the document's
            // place while the old text was copied. The new text is then in a
            // file that no longer has the name, so it is not saved.
            #[cfg(unix)]
            if status_at(&self.handle, &self.name).ok().map(|now| now.id) != identity(&file) {
                return Err(FILE_CHANGED.to_string());
            }
            return Ok(());
        };
        let mut old_text = copy.as_file();
        let restored = old_text
            .rewind()
            .and_then(|_| write(&mut file, &mut old_text));
        // Both writes fail the same way when the system refuses to change the
        // file at all. Then nothing needs to be put back.
        if restored.is_ok() || same_content(&file, old_text) {
            return Err(format!("Failed to write the file: {error}"));
        }
        let place = copy.keep();
        Err(format!(
            "Failed to write the file: {error}. Its old text couldn't be put back. \
             A copy of the old text is in {}",
            place.display()
        ))
    }

    /// Copies what `file` holds to a new file that only the user can open:
    /// beside the document, where it is easy to find, or else in the app's
    /// own folder.
    fn copy_text_of(&self, file: &mut File) -> io::Result<TempFile> {
        let beside = match self.keeps_what_is_made() {
            true => Err(ErrorKind::PermissionDenied.into()),
            false => self.copies_beside().and_then(|copies| copies.add(file)),
        };
        match beside {
            Ok(copy) => Ok(copy),
            Err(_) => self.copies_in_app_folder()?.add(file),
        }
    }

    /// True when a file that a save made in this folder could not be deleted
    /// again. Every further one would stay as well, so saves there write in
    /// place and keep the copy of the old text in the app's folder.
    #[cfg(unix)]
    fn keeps_what_is_made(&self) -> bool {
        undeletable()
            .lock()
            .is_ok_and(|folders| folders.contains(&self.path))
    }
    #[cfg(not(unix))]
    fn keeps_what_is_made(&self) -> bool {
        false
    }

    #[cfg(unix)]
    fn copies_beside(&self) -> io::Result<Copies> {
        Ok(Copies {
            handle: self.handle.try_clone()?,
            path: self.path.clone(),
            prefix: format!("{}{COPY_MARK}", copy_label(&self.name)),
        })
    }
    /// A file there gets the access list of its folder, and the document may
    /// be more private than that.
    #[cfg(not(unix))]
    fn copies_beside(&self) -> io::Result<Copies> {
        Err(ErrorKind::Unsupported.into())
    }

    fn copies_in_app_folder(&self) -> io::Result<Copies> {
        let path = app_copies_folder().ok_or(ErrorKind::NotFound)?;
        crate::ensure_private_dir(&path).map_err(io::Error::other)?;
        // Documents with the same name in different folders share this one.
        let place = crate::content_hash(self.location.as_os_str().as_encoded_bytes());
        Ok(Copies {
            #[cfg(unix)]
            handle: open_folder(&path)?,
            path,
            prefix: format!("{}-{}{COPY_MARK}", &place[..16], copy_label(&self.name)),
        })
    }

    /// Renames the document to `new`, in the same folder and never over
    /// another file.
    pub(crate) fn rename(&self, new: &OsStr) -> io::Result<()> {
        // On volumes that ignore letter case, a name that differs only in
        // that already is this file.
        let lower = |name: &OsStr| name.to_string_lossy().to_lowercase();
        if self.name != new && lower(&self.name) == lower(new) && self.is_same_entry(new) {
            return self.rename_over(new);
        }
        self.rename_exclusive(new)
    }

    /// True when `other` is a name of the document as well.
    #[cfg(unix)]
    pub(crate) fn is_same_entry(&self, other: &OsStr) -> bool {
        same_entry(&self.handle, &self.name, other)
    }
    #[cfg(not(unix))]
    pub(crate) fn is_same_entry(&self, other: &OsStr) -> bool {
        same_entry(&self.path, &self.name, other)
    }

    /// The path of the file just renamed to `new`, spelled the way the disk
    /// has it: some volumes store accented letters differently. Only the
    /// spelling can differ. The place is the one that was checked.
    pub(crate) fn location_of(&self, new: &OsStr) -> PathBuf {
        let typed = self.location.with_file_name(new);
        #[cfg(unix)]
        let folder = &self.handle;
        #[cfg(not(unix))]
        let folder = &self.path;
        crate::canonical_form(&typed)
            .filter(|found| {
                found.parent() == typed.parent()
                    && found
                        .file_name()
                        .is_some_and(|name| same_entry(folder, new, name))
            })
            .unwrap_or(typed)
    }

    #[cfg(unix)]
    fn rename_over(&self, new: &OsStr) -> io::Result<()> {
        rename_at(&self.handle, &self.name, &self.handle, new)
    }
    #[cfg(not(unix))]
    fn rename_over(&self, new: &OsStr) -> io::Result<()> {
        fs::rename(self.path.join(&self.name), self.path.join(new))
    }

    /// macOS: a rename that fails if the destination exists.
    #[cfg(target_os = "macos")]
    fn rename_exclusive(&self, new: &OsStr) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let (from, to) = (c_name(&self.name)?, c_name(new)?);
        let folder = self.handle.as_raw_fd();
        // SAFETY: an open folder and two NUL-terminated names.
        succeeded(unsafe {
            libc::renameatx_np(
                folder,
                from.as_ptr(),
                folder,
                to.as_ptr(),
                libc::RENAME_EXCL,
            )
        })
    }

    /// Elsewhere: a hard link creates the destination only if it doesn't
    /// exist; removing the old name completes the rename. A crash in between
    /// can leave two names but can't destroy either file. Filesystems without
    /// hard links (FAT, exFAT, many SMB shares) fall back to a plain rename
    /// after checking that the destination does not exist.
    #[cfg(all(unix, not(target_os = "macos")))]
    fn rename_exclusive(&self, new: &OsStr) -> io::Result<()> {
        use std::os::fd::AsRawFd;
        let (from, to) = (c_name(&self.name)?, c_name(new)?);
        let folder = self.handle.as_raw_fd();
        // SAFETY: an open folder and two NUL-terminated names.
        let linked =
            succeeded(unsafe { libc::linkat(folder, from.as_ptr(), folder, to.as_ptr(), 0) });
        match linked {
            Ok(()) => remove_at(&self.handle, &self.name, 0).inspect_err(|_| {
                let _ = remove_at(&self.handle, new, 0);
            }),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(error),
            Err(error) => match status_at(&self.handle, new) {
                Err(missing) if missing.kind() == ErrorKind::NotFound => self.rename_over(new),
                _ => Err(error),
            },
        }
    }
    #[cfg(not(unix))]
    fn rename_exclusive(&self, new: &OsStr) -> io::Result<()> {
        let (from, to) = (self.path.join(&self.name), self.path.join(new));
        match fs::hard_link(&from, &to) {
            Ok(()) => fs::remove_file(&from).inspect_err(|_| {
                let _ = fs::remove_file(&to);
            }),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => Err(error),
            Err(error) => match fs::symlink_metadata(&to) {
                Err(missing) if missing.kind() == ErrorKind::NotFound => fs::rename(&from, &to),
                _ => Err(error),
            },
        }
    }
}

/// True when the system does not allow this file to be replaced, as opposed
/// to a disk that is full or failing.
fn replacing_is_refused(error: &io::Error) -> bool {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    matches!(
        error.kind(),
        ErrorKind::PermissionDenied
            | ErrorKind::ResourceBusy
            // Content that was prepared in the app's folder, for a document on
            // another volume.
            | ErrorKind::CrossesDevices
    ) || cfg!(windows) && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)
}

/// True when both files hold the same bytes. False when that can't be read.
fn same_content(mut one: &File, mut other: &File) -> bool {
    let length = |file: &File| file.metadata().map(|metadata| metadata.len()).ok();
    if length(one).is_none() || length(one) != length(other) {
        return false;
    }
    if one.rewind().is_err() || other.rewind().is_err() {
        return false;
    }
    let fill = |from: &mut &File, buffer: &mut [u8]| -> io::Result<usize> {
        let mut filled = 0;
        while filled < buffer.len() {
            match from.read(&mut buffer[filled..]) {
                Ok(0) => break,
                Ok(read) => filled += read,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(filled)
    };
    let (mut left, mut right) = (vec![0u8; 64 * 1024], vec![0u8; 64 * 1024]);
    loop {
        match (fill(&mut one, &mut left), fill(&mut other, &mut right)) {
            (Ok(0), Ok(0)) => return true,
            (Ok(a), Ok(b)) if a == b && left[..a] == right[..b] => {}
            _ => return false,
        }
    }
}

fn cant_replace(error: &io::Error) -> String {
    format!("Failed to replace destination file: {error}")
}

fn not_writable(error: &io::Error) -> String {
    format!("Failed to open the file for writing: {error}")
}

fn replace_content(file: &mut File, content: &mut dyn Read) -> io::Result<()> {
    file.rewind()?;
    file.set_len(0)?;
    io::copy(content, file)?;
    file.sync_all()
}

/// Which of `locations`, where the open folder says it is, `allowed` accepts.
///
/// The system can report another spelling than the one that was granted, as
/// on Linux for volumes that ignore letter case, or nothing at all. The path
/// itself is then good enough, if it leads to the open folder without passing
/// through a link.
fn allowed_location(
    locations: Vec<PathBuf>,
    handle: &File,
    path: &Path,
    allowed: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
    locations
        .into_iter()
        .find(|folder| allowed(folder))
        .or_else(|| {
            let resolved = fs::canonicalize(path).ok()?;
            (allowed(&resolved) && leads_to(&resolved, handle)).then_some(resolved)
        })
}

/// Runs `open` again for a moment while another program keeps the file to
/// itself: a sharing violation on Windows (log tailers, antivirus), a lease
/// that is being given back on Linux (file servers).
fn when_free<T>(mut open: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    const ERROR_SHARING_VIOLATION: i32 = 32;
    let mut attempt = 0;
    loop {
        match open() {
            Err(error)
                if attempt < 5
                    && (error.kind() == ErrorKind::WouldBlock
                        || cfg!(windows)
                            && error.raw_os_error() == Some(ERROR_SHARING_VIOLATION)) =>
            {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(100 * attempt));
            }
            result => return result,
        }
    }
}

/// Copies of the old text of one document, in one folder.
struct Copies {
    #[cfg(unix)]
    handle: File,
    path: PathBuf,
    /// What the names of this document's copies start with.
    prefix: String,
}

impl Copies {
    /// Returns once the copy is on the disk. It is removed again when dropped.
    fn add(&self, file: &mut File) -> io::Result<TempFile> {
        #[cfg(unix)]
        let copy = create_private(&self.handle, &self.path, &self.prefix)?;
        #[cfg(not(unix))]
        let copy = create_private(&self.path, &self.prefix)?;
        file.rewind()?;
        io::copy(file, &mut copy.as_file())?;
        copy.as_file().sync_all()?;
        // Some network folders can't be flushed; the copy itself has been.
        #[cfg(unix)]
        let _ = sync_folder(&self.handle);
        Ok(copy)
    }
}

/// The document's name as part of another file name, which has a length limit.
fn copy_label(name: &OsStr) -> String {
    match name.to_str() {
        Some(name) if name.len() <= 200 => name.to_string(),
        _ => crate::content_hash(name.as_encoded_bytes())[..16].to_string(),
    }
}

/// In the app's config folder, which only the user can open.
#[cfg(not(test))]
fn app_copies_folder() -> Option<PathBuf> {
    let config = dirs::config_dir()?.join("com.zitrino.zitext");
    Some(config.join("backups"))
}
/// Tests must not touch the data of an installed copy: each one that needs
/// the folder names its own with `keep_copies_in`.
#[cfg(test)]
fn app_copies_folder() -> Option<PathBuf> {
    tests::APP_COPIES.with_borrow(|folder| folder.clone())
}

/// Where saves made by the calling test keep copies that can't be beside the
/// document.
#[cfg(test)]
pub(crate) fn keep_copies_in(folder: PathBuf) {
    tests::APP_COPIES.set(Some(folder));
}

/// A new file that is deleted again when dropped, unless it was published or
/// kept.
#[cfg(unix)]
pub(crate) struct TempFile {
    file: File,
    /// Deleting goes through the open folder, so it can't miss the file when
    /// the folder is moved meanwhile.
    folder: File,
    path: PathBuf,
    /// It already has the document's own name (see `create_document`).
    is_document: bool,
    done: bool,
}
#[cfg(not(unix))]
pub(crate) struct TempFile {
    file: NamedTempFile,
}

#[cfg(unix)]
impl TempFile {
    pub(crate) fn as_file(&self) -> &File {
        &self.file
    }

    fn keep(mut self) -> PathBuf {
        self.done = true;
        self.path.clone()
    }

    fn remove(&self) -> io::Result<()> {
        if self.is_document && !self.has_its_name()? {
            return Ok(());
        }
        remove_at(&self.folder, self.path.file_name().unwrap_or_default(), 0)
    }

    /// False when another program has put its own file under this name.
    fn has_its_name(&self) -> io::Result<bool> {
        let name = self.path.file_name().unwrap_or_default();
        Ok(status_at(&self.folder, name)?.id == status_of(&self.file)?.id)
    }
}
#[cfg(not(unix))]
impl TempFile {
    pub(crate) fn as_file(&self) -> &File {
        self.file.as_file()
    }

    fn keep(self) -> PathBuf {
        match self.file.keep() {
            Ok((_, path)) => path,
            // It only stays marked as temporary.
            Err(mut error) => {
                error.file.disable_cleanup(true);
                error.file.path().to_path_buf()
            }
        }
    }
}

#[cfg(unix)]
impl Drop for TempFile {
    fn drop(&mut self) {
        if self.done || self.remove().is_ok() {
            return;
        }
        // An access list taken over from the document can forbid it.
        let _ = remove_access_list(&self.file);
        let Err(error) = self.remove() else {
            return;
        };
        // The folder lets files be made but not deleted. This one stays, but
        // without the text, and the folder is remembered.
        if error.kind() == ErrorKind::PermissionDenied {
            let _ = self.file.set_len(0);
            if let (Some(folder), Ok(mut folders)) = (self.path.parent(), undeletable().lock()) {
                folders.insert(folder.to_path_buf());
            }
        }
    }
}

/// Folders in which a file made by a save could not be deleted again (see
/// `keeps_what_is_made`), until the app is closed.
#[cfg(unix)]
fn undeletable() -> &'static std::sync::Mutex<std::collections::HashSet<PathBuf>> {
    static FOLDERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<PathBuf>>> =
        std::sync::OnceLock::new();
    FOLDERS.get_or_init(Default::default)
}

impl Write for TempFile {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.as_file().write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.as_file().flush()
    }
}

/// The file a save replaces.
pub(crate) struct Original {
    /// None when the system can't tell.
    id: Option<FileId>,
    /// None when the user may not read it.
    #[cfg(unix)]
    file: Option<File>,
    #[cfg(unix)]
    status: Status,
    #[cfg(windows)]
    metadata: fs::Metadata,
    #[cfg(windows)]
    path: PathBuf,
}

#[cfg(unix)]
impl Original {
    fn has_other_links(&self) -> bool {
        self.status.links > 1
    }

    /// Gives `temp` the owner, group, permissions and access list of the
    /// original. False when it could end up readable by anyone else.
    pub(crate) fn copy_access_to(&self, temp: &TempFile) -> bool {
        use std::os::fd::AsRawFd;
        const KEEP: u32 = u32::MAX;
        let temp = temp.as_file();
        let (Some(original), Ok(current)) = (&self.file, status_of(temp)) else {
            return false;
        };
        let (uid, gid) = (self.status.uid, self.status.gid);
        // SAFETY: an open file; -1 leaves the other id as it is.
        let change = |uid, gid| unsafe { libc::fchown(temp.as_raw_fd(), uid, gid) } == 0;
        if current.uid != uid && !change(uid, KEEP) {
            return false;
        }
        let same_group = current.gid == gid || change(KEEP, gid);
        let Ok(has_access_list) = copy_access_list(original, temp) else {
            return false;
        };
        let mode = self.status.mode;
        // A file moved here from elsewhere can belong to a group the user is
        // not in. That makes no difference while the group may do exactly
        // what everyone else may.
        let group_matters = has_access_list || (mode >> 3) & 0o7 != mode & 0o7;
        if !same_group && group_matters {
            return false;
        }
        set_mode(temp, mode).is_ok() && status_of(temp).is_ok_and(|now| now.mode == mode)
    }

    /// For a replacement that can't get the original's owner or group: anyone
    /// but the user may do only what both the group and everyone else could,
    /// because who is in which of the two changes. Nobody else gets access if
    /// there was an access list, or there may have been one: it can have shut
    /// out people the permissions alone let in.
    pub(crate) fn restrict_access_of(
        &self,
        temp: &TempFile,
        _reason: &io::Error,
    ) -> Result<(), String> {
        let mode = self.status.mode;
        let shared = match self.file.as_ref().map(has_access_list) {
            Some(Ok(false)) => mode & (mode >> 3) & 0o7,
            _ => 0,
        };
        remove_access_list(temp.as_file())
            .and_then(|_| set_mode(temp.as_file(), (mode & 0o700) | (shared << 3) | shared))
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
    pub(crate) fn copy_access_to(&self, temp: &TempFile) -> bool {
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
        match (access_list(&self.path), access_list(temp.file.path())) {
            (Some(original), Some(new)) => access_rules(&original) == access_rules(&new),
            // A volume without access lists.
            (None, None) => true,
            _ => false,
        }
    }

    pub(crate) fn restrict_access_of(
        &self,
        _temp: &TempFile,
        reason: &io::Error,
    ) -> Result<(), String> {
        Err(format!("Failed to write the file: {reason}"))
    }

    fn copy_attributes_to(&self, _temp: &File) {}
}

// ---------------------------------------------------------------------------
// Unix
// ---------------------------------------------------------------------------

/// To reach what is in a folder without the right to list it.
#[cfg(any(target_os = "linux", target_os = "android"))]
const REACH_ONLY: libc::c_int = libc::O_PATH;
#[cfg(target_os = "macos")]
const REACH_ONLY: libc::c_int = libc::O_SEARCH;
#[cfg(all(
    unix,
    not(any(target_os = "linux", target_os = "android", target_os = "macos"))
))]
const REACH_ONLY: libc::c_int = 0;

#[cfg(unix)]
fn c_name(name: &OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(|_| ErrorKind::InvalidInput.into())
}

#[cfg(unix)]
fn succeeded(result: libc::c_int) -> io::Result<()> {
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// What a save needs to know about a file.
#[cfg(unix)]
struct Status {
    id: FileId,
    regular: bool,
    /// Permissions, with the set-user, set-group and sticky bits.
    mode: u32,
    uid: libc::uid_t,
    gid: libc::gid_t,
    links: u64,
}

#[cfg(unix)]
// The width of these fields differs between systems.
#[allow(clippy::unnecessary_cast)]
fn read_status(ask: impl FnOnce(*mut libc::stat) -> libc::c_int) -> io::Result<Status> {
    // SAFETY: plain numbers, for which all zeros is a valid value.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    succeeded(ask(&mut stat))?;
    Ok(Status {
        id: (stat.st_dev as u64, stat.st_ino as u64),
        regular: stat.st_mode & libc::S_IFMT == libc::S_IFREG,
        mode: stat.st_mode as u32 & 0o7777,
        uid: stat.st_uid,
        gid: stat.st_gid,
        links: stat.st_nlink as u64,
    })
}

#[cfg(unix)]
fn status_of(file: &File) -> io::Result<Status> {
    use std::os::fd::AsRawFd;
    // SAFETY: an open file and a buffer for the answer.
    read_status(|stat| unsafe { libc::fstat(file.as_raw_fd(), stat) })
}

/// The status of `name` in `folder` itself, not of what a link leads to.
#[cfg(unix)]
fn status_at(folder: &File, name: &OsStr) -> io::Result<Status> {
    use std::os::fd::AsRawFd;
    let name = c_name(name)?;
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: an open folder, a NUL-terminated name, a buffer for the answer.
    read_status(|stat| unsafe { libc::fstatat(folder.as_raw_fd(), name.as_ptr(), stat, flags) })
}

#[cfg(unix)]
fn identity(file: &File) -> Option<FileId> {
    status_of(file).ok().map(|status| status.id)
}

/// True when both names lead to the same file in `folder`.
#[cfg(unix)]
fn same_entry(folder: &File, one: &OsStr, other: &OsStr) -> bool {
    match (status_at(folder, one), status_at(folder, other)) {
        (Ok(one), Ok(other)) => one.id == other.id,
        _ => false,
    }
}

#[cfg(unix)]
fn rename_at(from: &File, name: &OsStr, to: &File, new: &OsStr) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let (name, new) = (c_name(name)?, c_name(new)?);
    // SAFETY: two open folders and two NUL-terminated names.
    succeeded(unsafe {
        libc::renameat(
            from.as_raw_fd(),
            name.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
        )
    })
}

#[cfg(unix)]
fn remove_at(folder: &File, name: &OsStr, flags: libc::c_int) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let name = c_name(name)?;
    // SAFETY: an open folder and a NUL-terminated name.
    succeeded(unsafe { libc::unlinkat(folder.as_raw_fd(), name.as_ptr(), flags) })
}

#[cfg(unix)]
fn sync_folder(folder: &File) -> io::Result<()> {
    match folder.sync_all() {
        // Opened without permission to list the folder; can't be flushed.
        Err(error) if error.raw_os_error() == Some(libc::EBADF) => Ok(()),
        result => result,
    }
}

/// Creates an empty file with an unpredictable name.
#[cfg(unix)]
fn create_in(folder: &File, path: &Path, prefix: &str, mode: u32) -> io::Result<TempFile> {
    let cleanup = folder.try_clone()?;
    let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
    let (file, path) = tempfile::Builder::new()
        .prefix(prefix)
        .make_in(path, |path| {
            open_at(folder, path.file_name().unwrap_or_default(), flags, mode)
        })?
        .into_parts();
    Ok(TempFile {
        file,
        folder: cleanup,
        // From here on TempFile deletes it.
        path: path.keep()?,
        is_document: false,
        done: false,
    })
}

/// The same for a file that nobody but the user can open, not even while it
/// is empty: who has it open by then can read what is written later.
#[cfg(unix)]
fn create_private(folder: &File, path: &Path, prefix: &str) -> io::Result<TempFile> {
    #[allow(unused_mut)]
    let mut temp = create_in(folder, path, prefix, 0o600)?;
    // On Linux 0600 also limits an access list that the folder hands to new
    // files. On macOS such a list counts in full.
    #[cfg(target_os = "macos")]
    if !matches!(has_access_list(&temp.file), Ok(false)) {
        // A list that forbids deleting the file would also keep the new one
        // from taking its place.
        let _ = remove_access_list(&temp.file);
        let name = temp.path.file_name().unwrap_or_default();
        temp.file = create_without_access_list(folder, name)
            // Treated like a folder that does not allow new files.
            .map_err(|error| io::Error::new(ErrorKind::PermissionDenied, error))?;
    }
    Ok(temp)
}

/// Puts an empty owner-only file in the place of the one called `name`. It is
/// made in a folder of its own, which has no access list to hand to new files
/// any more, and then moved. Moving a file doesn't give it a new list.
#[cfg(target_os = "macos")]
fn create_without_access_list(folder: &File, name: &OsStr) -> io::Result<File> {
    use std::os::fd::AsRawFd;
    let mut shelter = name.to_os_string();
    shelter.push(".d");
    let c_shelter = c_name(&shelter)?;
    // SAFETY: an open folder and a NUL-terminated name.
    succeeded(unsafe { libc::mkdirat(folder.as_raw_fd(), c_shelter.as_ptr(), 0o700) })?;
    let made = open_at(folder, &shelter, libc::O_RDONLY | libc::O_DIRECTORY, 0).and_then(|inner| {
        remove_access_list(&inner)?;
        let flags = libc::O_RDWR | libc::O_CREAT | libc::O_EXCL;
        let file = open_at(&inner, name, flags, 0o600)?;
        let moved = match has_access_list(&file) {
            Ok(false) => rename_at(&inner, name, folder, name),
            Ok(true) => Err(ErrorKind::PermissionDenied.into()),
            Err(error) => Err(error),
        };
        if moved.is_err() {
            let _ = remove_at(&inner, name, 0);
        }
        moved.map(|_| file)
    });
    let _ = remove_at(folder, &shelter, libc::AT_REMOVEDIR);
    made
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

/// True when `path` is the open folder `handle` and passes through no link.
/// Every part is opened from the one before it, so links can't be swapped in
/// while it is followed.
#[cfg(unix)]
fn leads_to(path: &Path, handle: &File) -> bool {
    use std::path::Component;
    let open = || -> io::Result<File> {
        let mut folder = open_folder(Path::new("/"))?;
        for part in path.components() {
            folder = match part {
                Component::RootDir => continue,
                Component::Normal(name) => {
                    open_at(&folder, name, libc::O_DIRECTORY | REACH_ONLY, 0)?
                }
                _ => return Err(ErrorKind::InvalidInput.into()),
            };
        }
        Ok(folder)
    };
    path.is_absolute() && open().is_ok_and(|folder| identity(&folder) == identity(handle))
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

    pub(super) fn has_access_list(file: &File) -> io::Result<bool> {
        Ok(read(file)?.is_some())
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

    pub(super) fn has_access_list(file: &File) -> io::Result<bool> {
        Ok(read(file)?.is_some())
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

    pub(super) fn has_access_list(_file: &File) -> io::Result<bool> {
        Ok(false)
    }
    pub(super) fn copy_access_list(_from: &File, _to: &File) -> io::Result<bool> {
        Ok(false)
    }
    pub(super) fn remove_access_list(_file: &File) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(unix)]
use access_list::{copy_access_list, has_access_list, remove_access_list};

// ---------------------------------------------------------------------------
// Windows
// ---------------------------------------------------------------------------

/// While this handle is open Windows does not let the folder be renamed or
/// deleted: it is opened without sharing either. Somebody who has it open to
/// rename it makes this fail, and then nothing is saved there.
#[cfg(windows)]
fn open_folder(path: &Path) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_SHARE_READ: u32 = 1;
    const FILE_SHARE_WRITE: u32 = 2;
    const FILE_READ_ATTRIBUTES: u32 = 0x80;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    let locked = when_free(|| {
        fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
    });
    match locked {
        // The user may not list it. This handle doesn't hold the folder in
        // place, but still tells where a file created in it should be.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path),
        result => result,
    }
}

/// Windows resolves a path the same way it reports where a handle is, so
/// there is nothing more to learn from the path.
#[cfg(not(unix))]
fn leads_to(_path: &Path, _handle: &File) -> bool {
    false
}

#[cfg(not(unix))]
fn sync_folder(_folder: &File) -> io::Result<()> {
    Ok(())
}

#[cfg(windows)]
fn identity(file: &File) -> Option<FileId> {
    use std::os::windows::io::AsRawHandle;
    let (volume, index, _) = crate::windows_by_handle_info(file.as_raw_handle())?;
    Some((volume.into(), index))
}

/// True when both names lead to the same file in `folder`.
#[cfg(not(unix))]
fn same_entry(folder: &Path, one: &OsStr, other: &OsStr) -> bool {
    let id = |name: &OsStr| {
        let path = folder.join(name);
        let metadata = fs::symlink_metadata(&path).ok()?;
        Some(crate::file_identity(&path, &metadata)).filter(|id| !id.is_empty())
    };
    id(one).is_some_and(|one| id(other) == Some(one))
}

/// Creates an empty file with an unpredictable name. It gets the access list
/// of its folder.
#[cfg(not(unix))]
fn create_private(folder: &Path, prefix: &str) -> io::Result<TempFile> {
    let file = tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(folder)?;
    Ok(TempFile { file })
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

/// True when a file at `file` is in the folder at `folder`. Not when the
/// system couldn't tell where one of them is.
#[cfg_attr(unix, allow(dead_code))]
fn lies_in(file: &[PathBuf], folder: &[PathBuf]) -> bool {
    !file.is_empty()
        && file
            .iter()
            .all(|file| folder.iter().any(|f| file.parent() == Some(f.as_path())))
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
    use std::cell::{Cell, RefCell};

    thread_local! {
        pub(super) static APP_COPIES: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    }

    /// A document in a folder with its real path.
    fn document(content: &[u8]) -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("temp directory");
        let folder = fs::canonicalize(directory.path()).unwrap().join("docs");
        fs::create_dir(&folder).unwrap();
        let path = folder.join("document.txt");
        fs::write(&path, content).unwrap();
        keep_copies_in(folder.with_file_name("own"));
        (directory, path)
    }

    fn save(path: &Path, bytes: &[u8]) -> Result<(), String> {
        save_document(path, bytes, None, |real| {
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

    #[cfg(unix)]
    #[test]
    fn a_document_made_without_a_temporary_file_is_kept_only_when_finished() {
        let (_directory, path) = document(b"old");
        let folder = DocumentFolder::open(&path, |_| true).unwrap();
        let taken = folder.create_document().err().unwrap();
        assert_eq!(taken.kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"old");

        let new = path.with_file_name("new.txt");
        let folder = DocumentFolder::open(&new, |_| true).unwrap();
        drop(folder.create_document().unwrap());
        assert!(!new.exists(), "a save that failed leaves nothing");

        // A file that another program put there meanwhile is not deleted.
        let unfinished = folder.create_document().unwrap();
        fs::remove_file(&new).unwrap();
        fs::write(&new, b"theirs").unwrap();
        assert!(folder.publish(unfinished).is_err());
        assert_eq!(fs::read(&new).unwrap(), b"theirs");

        fs::remove_file(&new).unwrap();
        let mut finished = folder.create_document().unwrap();
        finished.write_all(b"text").unwrap();
        folder.publish(finished).unwrap();
        assert_eq!(fs::read(&new).unwrap(), b"text");
    }

    /// Runs the calling test again in a process that may write nowhere but at
    /// `writable`, like a store build after the Save panel.
    #[cfg(target_os = "macos")]
    fn run_confined(test: &str, writable: &[&Path]) {
        let mut rules = String::from("(version 1)(allow default)(deny file-write*)");
        for path in writable {
            rules.push_str(&format!("(allow file-write* (literal {path:?}))"));
        }
        let run = std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &rules])
            .arg(std::env::current_exe().unwrap())
            .args(["--exact", &format!("save::tests::{test}")])
            .env(CONFINED, writable[0])
            .output()
            .unwrap();
        let output = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success(), "{output}");
        assert!(output.contains("1 passed"), "{output}");
    }
    #[cfg(target_os = "macos")]
    const CONFINED: &str = "ZITEXT_TEST_CONFINED_TO";

    #[cfg(target_os = "macos")]
    #[test]
    fn a_new_document_is_saved_where_nothing_else_may_be_made() {
        const NAME: &str = "a_new_document_is_saved_where_nothing_else_may_be_made";
        if let Some(path) = std::env::var_os(CONFINED).map(PathBuf::from) {
            let beside = path.with_file_name("beside.txt");
            assert!(fs::write(&beside, b"text").is_err(), "not confined");
            assert!(save(&beside, b"text").is_err());
            save(&path, b"first").unwrap();
            return;
        }
        let (_directory, path) = document(b"old");
        let new = path.with_file_name("new \"file\".txt");
        run_confined(NAME, &[&new]);
        assert_eq!(fs::read(&new).unwrap(), b"first");
        let folder = fs::read_dir(path.parent().unwrap()).unwrap();
        assert_eq!(folder.count(), 2, "only the old and the new document");
    }

    #[test]
    fn overwriting_in_place_shortens_the_file() {
        let (_directory, path) = document(b"old and longer");
        let folder = DocumentFolder::open(&path, |_| true).unwrap();
        let original = folder.original().unwrap().unwrap();
        folder.write_in_place(&original, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn refuses_a_folder_that_is_somewhere_else() {
        let (_directory, path) = document(b"old");
        let error = save_document(&path, b"new", None, |_| false).unwrap_err();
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
        let saved = open.original().unwrap().unwrap();
        open.write_in_place(&saved, b"in place").unwrap();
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
        assert!(open.open_for_overwrite().is_err());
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
            (0o604, 0o600),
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
    fn chmod(arguments: &[&str], path: &Path) {
        let status = std::process::Command::new("/bin/chmod")
            .args(arguments)
            .arg(path)
            .status();
        assert!(status.unwrap().success());
    }

    #[cfg(target_os = "macos")]
    fn rules(path: &Path) -> Vec<String> {
        let output = std::process::Command::new("/bin/ls")
            .arg("-led")
            .arg(path)
            .output()
            .unwrap();
        let listing = String::from_utf8(output.stdout).unwrap();
        listing.lines().skip(1).map(str::to_string).collect()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn keeps_the_access_list() {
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

    /// Copies of old text in `folder`, by name.
    fn copies(folder: &Path) -> Vec<PathBuf> {
        let mut found: Vec<_> = fs::read_dir(folder)
            .map(|entries| entries.flatten().map(|entry| entry.path()).collect())
            .unwrap_or_default();
        found.retain(|path| path.to_string_lossy().contains(COPY_MARK));
        found
    }

    /// The document opened for overwriting, with a folder of its own for
    /// copies that can't be beside it.
    fn opened(path: &Path) -> (DocumentFolder, Original, File) {
        let own = path.parent().unwrap().with_file_name("own");
        APP_COPIES.set(Some(own));
        let folder = DocumentFolder::open(path, |_| true).unwrap();
        let original = folder.original().unwrap().unwrap();
        let file = folder.open_for_overwrite().unwrap();
        (folder, original, file)
    }

    /// Fails the first `times` writes halfway.
    fn failing(times: u32) -> impl Fn(&mut File, &mut dyn Read) -> io::Result<()> {
        let left = Cell::new(times);
        move |file, content| {
            if left.get() == 0 {
                return replace_content(file, content);
            }
            left.set(left.get() - 1);
            file.set_len(2)?;
            Err(ErrorKind::StorageFull.into())
        }
    }

    fn all_copies(path: &Path) -> Vec<PathBuf> {
        let folder = path.parent().unwrap();
        let mut found = copies(folder);
        found.extend(copies(&folder.with_file_name("own")));
        found
    }

    #[test]
    fn the_old_text_is_copied_before_it_is_overwritten() {
        let (_directory, path) = document(b"old text");
        let (folder, original, file) = opened(&path);
        let check = |file: &mut File, content: &mut dyn Read| {
            assert_eq!(fs::read(&path).unwrap(), b"old text");
            let found = all_copies(&path);
            assert_eq!(found.len(), 1);
            assert_eq!(fs::read(&found[0]).unwrap(), b"old text");
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(&found[0]).unwrap().permissions().mode();
                assert_eq!(mode & 0o777, 0o600);
            }
            // Cleaning up after interrupted saves must not remove it.
            let name = found[0].file_name().unwrap().to_string_lossy().to_string();
            assert!(!name.starts_with(TEMP_WRITE_PREFIX), "{name}");
            replace_content(file, content)
        };
        folder
            .overwrite_using(check, &original, file, &mut &b"new"[..])
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_failed_overwrite_puts_the_old_text_back() {
        let (_directory, path) = document(b"old text");
        let (folder, original, file) = opened(&path);
        let error = folder
            .overwrite_using(failing(1), &original, file, &mut &b"new"[..])
            .unwrap_err();
        assert!(error.starts_with("Failed to write the file:"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"old text");
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
    }

    #[test]
    fn old_text_that_cannot_be_put_back_is_kept() {
        let (_directory, path) = document(b"old text");
        let other = path.with_file_name("document.txt.md");
        fs::write(&other, b"another").unwrap();
        for path in [&other, &path] {
            let (folder, original, file) = opened(path);
            let error = folder
                .overwrite_using(failing(2), &original, file, &mut &b"new"[..])
                .unwrap_err();
            let named = |copy: &PathBuf| error.contains(&*copy.to_string_lossy());
            assert!(all_copies(path).iter().any(named), "{error}");
        }
        assert_eq!(fs::read(&path).unwrap(), b"ol");
        let kept = all_copies(&path);
        assert_eq!(kept.len(), 2);

        // The text may have been typed into what was left of the file.
        let checked = CheckedFile::from(File::open(&path).unwrap());
        save_document(&path, b"ol, continued", Some(&checked), |_| true).unwrap();
        assert_eq!(all_copies(&path).len(), 2);

        // Nor does replacing whatever is there remove them: that is what the
        // editor does when the user overwrites after a conflict, with text
        // that may still be built on what was left.
        save(&path, b"ol, continued more").unwrap();
        assert_eq!(all_copies(&path), kept);
        let texts: Vec<_> = kept.iter().map(|copy| fs::read(copy).unwrap()).collect();
        assert!(texts.contains(&b"old text".to_vec()) && texts.contains(&b"another".to_vec()));
    }

    #[cfg(unix)]
    #[test]
    fn nothing_is_overwritten_without_a_copy() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, path) = document(b"old text");
        let folder = path.parent().unwrap();
        // SAFETY: no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            // Permissions don't stop this user.
            return;
        }
        let own = folder.with_file_name("own");
        let set = |mode| fs::set_permissions(folder, fs::Permissions::from_mode(mode)).unwrap();

        // The folder allows no new files: the copy goes to the app's folder.
        APP_COPIES.set(Some(own.clone()));
        set(0o500);
        let result = save(&path, b"new text");
        set(0o700);
        result.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new text");
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
        assert_eq!(
            fs::metadata(&own).unwrap().permissions().mode() & 0o777,
            0o700
        );

        // Nor is there a place in the app's folder.
        fs::remove_dir(&own).unwrap();
        fs::write(&own, b"in the way").unwrap();
        set(0o500);
        let result = save(&path, b"newer text");
        set(0o700);
        let error = result.unwrap_err();
        assert!(error.contains("nothing was changed"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"new text");
    }

    #[test]
    fn copies_have_names_a_folder_can_store() {
        let long = "a".repeat(255);
        assert_eq!(copy_label(OsStr::new("notes.txt")), "notes.txt");
        assert_eq!(copy_label(OsStr::new(&long)).len(), 16);
        let (_directory, path) = document(b"");
        let path = path.with_file_name(format!("{}.txt", "b".repeat(251)));
        fs::write(&path, b"old").unwrap();
        let (folder, original, file) = opened(&path);
        folder.overwrite(&original, file, b"new").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    /// The way most programs save: a new file takes the document's name.
    #[cfg(unix)]
    fn save_as_another_program(path: &Path) {
        let theirs = path.with_file_name("theirs");
        fs::write(&theirs, b"their version").unwrap();
        fs::rename(&theirs, path).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_version_saved_meanwhile_by_another_program_is_not_replaced() {
        let (_directory, path) = document(b"old");
        let folder = DocumentFolder::open(&path, |_| true).unwrap();
        let original = folder.original().unwrap();
        save_as_another_program(&path);
        let error = folder.replace(original.as_ref(), b"new").unwrap_err();
        assert_eq!(error, FILE_CHANGED);
        assert_eq!(fs::read(&path).unwrap(), b"their version");
        assert_eq!(leftovers(path.parent().unwrap()), 0);

        // Nor is a file that appears where there was none.
        let new = path.with_file_name("new.txt");
        let folder = DocumentFolder::open(&new, |_| true).unwrap();
        assert!(folder.original().unwrap().is_none());
        fs::write(&new, b"theirs").unwrap();
        assert_eq!(folder.replace(None, b"mine").unwrap_err(), FILE_CHANGED);
        assert_eq!(fs::read(&new).unwrap(), b"theirs");
    }

    #[cfg(unix)]
    #[test]
    fn text_written_to_a_file_that_lost_its_name_is_not_saved() {
        let (_directory, path) = document(b"old");
        let (folder, original, file) = opened(&path);
        let swap = |file: &mut File, content: &mut dyn Read| {
            save_as_another_program(&path);
            replace_content(file, content)
        };
        let error = folder
            .overwrite_using(swap, &original, file, &mut &b"new"[..])
            .unwrap_err();
        assert_eq!(error, FILE_CHANGED);
        assert_eq!(fs::read(&path).unwrap(), b"their version");
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
    }

    #[test]
    fn a_file_that_was_never_changed_needs_no_copy() {
        let (_directory, path) = document(b"old text");
        let (folder, original, file) = opened(&path);
        let refuse = |_: &mut File, _: &mut dyn Read| -> io::Result<()> {
            Err(ErrorKind::PermissionDenied.into())
        };
        let error = folder
            .overwrite_using(refuse, &original, file, &mut &b"new"[..])
            .unwrap_err();
        assert!(!error.contains("copy"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"old text");
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
    }

    #[test]
    fn only_a_refusal_to_replace_leads_to_writing_in_place() {
        for kind in [
            ErrorKind::PermissionDenied,
            ErrorKind::ResourceBusy,
            ErrorKind::CrossesDevices,
        ] {
            assert!(replacing_is_refused(&kind.into()), "{kind:?}");
        }
        // The document is whole; writing over it on such a disk could end that.
        for kind in [
            ErrorKind::StorageFull,
            ErrorKind::ReadOnlyFilesystem,
            ErrorKind::NotFound,
            ErrorKind::Other,
        ] {
            assert!(!replacing_is_refused(&kind.into()), "{kind:?}");
        }
    }

    /// New files in this folder get a rule that forbids deleting them. The
    /// document itself has none.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_whose_new_files_may_not_be_deleted_still_gets_documents_replaced() {
        use std::os::unix::fs::MetadataExt;
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        chmod(&["+a", "group:everyone deny delete,file_inherit"], folder);
        let before = fs::metadata(&path).unwrap().ino();
        let result = save(&path, b"new");
        let left = fs::read_dir(folder).unwrap().count();
        chmod(&["-N"], folder);
        result.unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_ne!(fs::metadata(&path).unwrap().ino(), before, "in place");
        assert_eq!(left, 1, "only the document");
    }

    /// Files can be made in this folder, but not deleted or renamed.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_folder_that_forbids_deleting_is_not_filled_with_files() {
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        chmod(&["+a", "group:everyone deny delete_child"], folder);
        let results: Vec<_> = (0..3)
            .map(|n| save(&path, format!("text {n}").as_bytes()))
            .collect();
        let mut left: Vec<_> = fs::read_dir(folder)
            .unwrap()
            .flatten()
            .map(|entry| (entry.file_name(), entry.metadata().unwrap().len()))
            .filter(|(name, _)| name != "document.txt")
            .collect();
        chmod(&["-N"], folder);
        for result in results {
            result.unwrap();
        }
        assert_eq!(fs::read(&path).unwrap(), b"text 2");
        // What the first save could not delete stays, without the text. The
        // saves after it add nothing.
        let (name, length) = left.pop().expect("one file");
        assert!(name.to_string_lossy().starts_with(TEMP_WRITE_PREFIX));
        assert_eq!((length, left.len()), (0, 0));
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
    }

    #[test]
    fn only_the_compared_file_is_replaced() {
        let (_directory, path) = document(b"old");
        let other = path.parent().unwrap().with_file_name("other.txt");
        // What takes the document's name between the comparison and the save.
        let swaps: [&dyn Fn(); 3] = [
            &|| fs::hard_link(&other, &path).unwrap(),
            &|| fs::write(&path, b"old").unwrap(),
            &|| {},
        ];
        for swap in swaps {
            let _ = fs::remove_file(&path);
            fs::write(&path, b"old").unwrap();
            fs::write(&other, b"another file").unwrap();
            let checked = CheckedFile::from(File::open(&path).unwrap());
            let swapped = Cell::new(false);
            let result = save_document(&path, b"new", Some(&checked), |_| {
                if !swapped.replace(true) {
                    fs::rename(&path, path.with_file_name("aside.txt")).unwrap();
                    swap();
                }
                true
            });
            assert_eq!(result.unwrap_err(), FILE_CHANGED);
            assert_eq!(fs::read(&other).unwrap(), b"another file");
            assert!(fs::read(&path).map_or(true, |text| text != b"new"));
        }
        fs::write(&path, b"old").unwrap();
        let checked = CheckedFile::from(File::open(&path).unwrap());
        save_document(&path, b"new", Some(&checked), |_| true).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn a_file_that_takes_the_name_during_a_save_is_not_overwritten() {
        let (_directory, path) = document(b"old");
        let other = path.with_file_name("other.txt");
        fs::write(&other, b"another file").unwrap();
        let (folder, original, file) = opened(&path);
        drop(file);
        fs::rename(&path, path.with_file_name("aside.txt")).unwrap();
        fs::hard_link(&other, &path).unwrap();
        let error = folder.write_in_place(&original, b"new").unwrap_err();
        assert_eq!(error, FILE_CHANGED);
        assert_eq!(fs::read(&other).unwrap(), b"another file");
    }

    #[cfg(unix)]
    #[test]
    fn a_path_without_links_is_enough_when_the_system_reports_another_spelling() {
        use std::os::unix::fs::symlink;
        let (_directory, path) = document(b"");
        let folder = path.parent().unwrap();
        let handle = open_folder(folder).unwrap();
        let granted = |real: &Path| real == folder;
        let shouted = PathBuf::from(folder.to_string_lossy().to_uppercase());
        for locations in [vec![], vec![shouted.clone()]] {
            let found = allowed_location(locations, &handle, folder, granted);
            assert_eq!(found.as_deref(), Some(folder));
        }
        assert_eq!(allowed_location(vec![], &handle, folder, |_| false), None);

        // The path leads to another folder than the one that is open.
        let elsewhere = folder.with_file_name("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let other = open_folder(&elsewhere).unwrap();
        assert_eq!(allowed_location(vec![], &other, folder, granted), None);

        // It leads to the open folder, but through a link.
        assert!(leads_to(folder, &handle));
        let moved = folder.with_file_name("moved");
        fs::rename(folder, &moved).unwrap();
        symlink(&moved, folder).unwrap();
        assert!(!leads_to(folder, &handle));
        assert!(leads_to(&moved, &handle));
    }

    #[cfg(unix)]
    #[test]
    fn a_save_that_fails_after_the_folder_moved_leaves_nothing() {
        use std::os::unix::fs::symlink;
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        let moved = folder.with_file_name("moved");
        let elsewhere = folder.with_file_name("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let open = DocumentFolder::open(&path, |_| true).unwrap();
        let mut temp = open.create_temp(true).unwrap();
        temp.write_all(b"new").unwrap();
        fs::rename(folder, &moved).unwrap();
        symlink(&elsewhere, folder).unwrap();
        // A folder in the document's place can't be replaced by a file.
        fs::remove_file(moved.join("document.txt")).unwrap();
        fs::create_dir(moved.join("document.txt")).unwrap();
        assert!(open.publish(temp).is_err());
        assert_eq!(leftovers(&moved), 0);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_document_that_may_not_be_deleted_is_saved_in_place() {
        let (_directory, path) = document(b"old");
        chmod(&["+a", "group:everyone deny delete"], &path);
        let before = rules(&path);
        assert_eq!(before.len(), 1);
        let result = save(&path, b"new");
        let after = rules(&path);
        let left = leftovers(path.parent().unwrap());
        // So that the folder can be removed.
        chmod(&["-RN"], path.parent().unwrap());
        result.unwrap();
        assert_eq!((after, left), (before, 0));
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(all_copies(&path), Vec::<PathBuf>::new());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_replacement_for_an_unreadable_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (_directory, path) = document(b"old");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        chmod(&["+a", "group:everyone deny read"], &path);
        save(&path, b"new").unwrap();
        let mode = fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_replacement_that_loses_the_access_list_is_owner_only() {
        let (_directory, path) = document(b"old");
        chmod(&["+a", "user:nobody deny read"], &path);
        let folder = DocumentFolder::open(&path, |_| true).unwrap();
        let original = folder.original().unwrap().unwrap();
        let temp = folder.create_temp(true).unwrap();
        let reason = io::Error::from(ErrorKind::PermissionDenied);
        original.restrict_access_of(&temp, &reason).unwrap();
        assert_eq!(status_of(temp.as_file()).unwrap().mode, 0o600);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn new_files_never_have_the_access_list_of_the_folder() {
        let (_directory, path) = document(b"old");
        let folder = path.parent().unwrap();
        let rule =
            "group:everyone allow read,delete,add_file,search,file_inherit,directory_inherit";
        chmod(&["+a", rule], folder);
        let (open, _, mut file) = opened(&path);
        let temp = open.create_temp(true).unwrap();
        assert_eq!(rules(&temp.path), Vec::<String>::new());
        let copy = open.copy_text_of(&mut file).unwrap();
        assert_eq!(copy.path.parent(), Some(folder));
        assert_eq!(rules(&copy.path), Vec::<String>::new());
        assert_eq!(fs::read(&copy.path).unwrap(), b"old");
        for made in [&temp, &copy] {
            assert_eq!(status_of(made.as_file()).unwrap().mode, 0o600);
        }
        // Only the document, the new file and the copy.
        assert_eq!(fs::read_dir(folder).unwrap().count(), 3);
    }

    #[test]
    fn waits_for_a_file_that_is_in_use_only_for_a_moment() {
        let calls = Cell::new(0);
        let open = |busy: u32, kind: ErrorKind| {
            calls.set(0);
            when_free(|| {
                calls.set(calls.get() + 1);
                if calls.get() <= busy {
                    return Err(io::Error::from(kind));
                }
                Ok(())
            })
        };
        open(2, ErrorKind::WouldBlock).unwrap();
        assert_eq!(calls.get(), 3);
        let error = open(100, ErrorKind::WouldBlock).unwrap_err();
        assert_eq!((error.kind(), calls.get()), (ErrorKind::WouldBlock, 6));
        open(1, ErrorKind::PermissionDenied).unwrap_err();
        assert_eq!(calls.get(), 1);
    }

    /// File servers hold leases on files that their clients have open.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_lease_delays_a_save_but_never_changes_what_it_does() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let (_directory, path) = document(b"old");
        // Several links: saved in place, which needs the file itself.
        fs::hard_link(&path, path.with_file_name("link.txt")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let before = fs::metadata(&path).unwrap().ino();
        // SAFETY: the signal that asks for the lease back must not end the
        // tests; nothing else here uses it.
        unsafe { libc::signal(libc::SIGIO, libc::SIG_IGN) };
        let lease = |file: &File, kind: libc::c_int| {
            // SAFETY: an open file.
            unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, kind) == 0 }
        };
        let holder = File::open(&path).unwrap();
        if !lease(&holder, libc::F_RDLCK) {
            // Not supported on this filesystem.
            return;
        }
        let error = save(&path, b"new").unwrap_err();
        assert!(error.contains("for writing"), "{error}");
        assert_eq!(fs::read(&path).unwrap(), b"old");
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(250));
            drop(holder);
        });
        save(&path, b"new").unwrap();
        release.join().unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(fs::metadata(&path).unwrap().ino(), before);
    }

    #[test]
    fn a_file_whose_place_is_unknown_is_not_in_the_folder() {
        let folder = [PathBuf::from("/docs")];
        let inside = [PathBuf::from("/docs/a.txt")];
        let outside = [PathBuf::from("/elsewhere/a.txt")];
        assert!(lies_in(&inside, &folder));
        assert!(!lies_in(&outside, &folder));
        assert!(!lies_in(&[], &folder));
        assert!(!lies_in(&inside, &[]));
    }

    #[cfg(unix)]
    #[test]
    fn a_rename_stays_in_the_folder_that_was_opened() {
        use std::os::unix::fs::symlink;
        let (_directory, path) = document(b"mine");
        let folder = path.parent().unwrap();
        let elsewhere = folder.with_file_name("elsewhere");
        let moved = folder.with_file_name("moved");
        fs::create_dir(&elsewhere).unwrap();
        fs::write(elsewhere.join("document.txt"), b"theirs").unwrap();
        let open = DocumentFolder::open(&path, |real| real == path).unwrap();
        fs::rename(folder, &moved).unwrap();
        symlink(&elsewhere, folder).unwrap();
        open.rename(OsStr::new("renamed.txt")).unwrap();
        assert_eq!(fs::read(moved.join("renamed.txt")).unwrap(), b"mine");
        assert_eq!(fs::read(elsewhere.join("document.txt")).unwrap(), b"theirs");
        assert!(!elsewhere.join("renamed.txt").exists());
        // The place that was checked, not where the path leads now.
        let location = open.location_of(OsStr::new("renamed.txt"));
        assert_eq!(location, path.with_file_name("renamed.txt"));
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
