//! Access to files of earlier sessions in the macOS App Sandbox.
//!
//! In the sandbox, choosing a file or folder gives the app access to it only
//! until it quits. To open it again after a restart, the app needs a
//! security-scoped bookmark: a token that macOS makes while there is access,
//! and that works for this app only.
//!
//! One is kept for each path the settings remember (recent files, the files of
//! the session and the open folder), in a file the renderer never sees. What
//! may be opened is still decided by the grants (see `grant_stored`): a
//! bookmark also finds a file that was moved, but such a file is not opened.
//!
//! Outside the sandbox none of this is needed, and nothing is stored.

use crate::{atomic_write_private, unmoved_place};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::Bool;
use objc2_foundation::{
    NSData, NSString, NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions, NSURL,
};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// Set only in the sandbox.
static BOOKMARKS: OnceLock<Mutex<Bookmarks>> = OnceLock::new();

pub(crate) fn is_sandboxed() -> bool {
    // Set by macOS for every sandboxed process.
    std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some()
}

/// Reads what earlier sessions kept in `file`.
pub(crate) fn load(file: PathBuf) {
    if is_sandboxed() {
        BOOKMARKS.get_or_init(|| Mutex::new(Bookmarks::read(file)));
    }
}

/// Makes a path from an earlier session usable again. False when macOS does
/// not allow it, so that the user has to choose the file once more.
pub(crate) fn regain_access(stored: &Path) -> bool {
    let Some(bookmarks) = BOOKMARKS.get() else {
        return true;
    };
    if let Ok(mut bookmarks) = bookmarks.lock() {
        bookmarks.open(stored);
    }
    // Without a bookmark it can be a file in the folder that is open.
    can_open(stored)
}

/// Keeps bookmarks for the paths in `stored` and no others. New ones are made
/// only for paths that are `allowed` now.
pub(crate) fn keep(stored: &[&str], allowed: impl Fn(&Path) -> bool) {
    if let Some(Ok(mut bookmarks)) = BOOKMARKS.get().map(Mutex::lock) {
        bookmarks.keep(stored, allowed);
    }
}

struct Bookmarks {
    file: PathBuf,
    /// The bookmark of each path, as hexadecimal digits.
    saved: BTreeMap<String, String>,
    /// Access lasts as long as the app runs, like that of a file the user
    /// chose: a save may still be going on when a tab is closed.
    open: HashMap<String, Retained<NSURL>>,
    /// Bookmarks that didn't lead to their path when they were used. The drive
    /// may only be missing for now, so they stay until there is a better one.
    unusable: HashSet<String>,
    /// Files that could only be read when their bookmark was made. It gives no
    /// more than that, so they get another one if they become writable.
    read_only: HashSet<String>,
    changed: bool,
}

impl Bookmarks {
    fn read(file: PathBuf) -> Self {
        let saved = fs::metadata(&file)
            .ok()
            .filter(|metadata| metadata.len() <= MAX_FILE_BYTES)
            .and_then(|_| fs::read(&file).ok())
            .and_then(|json| serde_json::from_slice(&json).ok())
            .unwrap_or_default();
        Bookmarks {
            file,
            saved,
            open: HashMap::new(),
            unusable: HashSet::new(),
            read_only: HashSet::new(),
            changed: false,
        }
    }

    fn keep(&mut self, stored: &[&str], allowed: impl Fn(&Path) -> bool) {
        let known = self.saved.len();
        self.saved.retain(|path, _| stored.contains(&path.as_str()));
        self.changed |= self.saved.len() != known;
        for &path in stored {
            let wanted = !self.saved.contains_key(path)
                || self.unusable.contains(path)
                || self.read_only.contains(path) && !is_read_only(Path::new(path));
            if wanted && allowed(Path::new(path)) {
                self.renew(path);
            }
        }
        if !self.changed {
            return;
        }
        // Not worth failing a save of the settings for. It is tried again with
        // the next one.
        let written = serde_json::to_vec(&self.saved)
            .map_err(|e| e.to_string())
            .and_then(|json| atomic_write_private(&self.file, &json));
        self.changed = written.is_err();
    }

    fn renew(&mut self, path: &str) {
        let place = Path::new(path);
        let whole = create(place, false);
        // macOS opens the file for writing when it makes a bookmark, unless
        // only reading is asked for.
        let read_only = whole.is_none();
        if read_only && self.read_only.contains(path) && !self.unusable.contains(path) {
            return; // no better than the one it has
        }
        if let Some(bookmark) = whole.or_else(|| create(place, true)) {
            self.saved.insert(path.to_string(), to_hex(&bookmark));
            self.unusable.remove(path);
            self.read_only.remove(path);
            if read_only {
                self.read_only.insert(path.to_string());
            }
            self.changed = true;
        }
    }

    fn open(&mut self, stored: &Path) {
        let path = stored.to_string_lossy().into_owned();
        if self.open.contains_key(&path) || !self.saved.contains_key(&path) {
            return;
        }
        let found = self
            .find(&path)
            // SAFETY: a URL that was made from a bookmark. It is kept, and the
            // access with it, until the app quits.
            .filter(|(url, _)| unsafe { url.startAccessingSecurityScopedResource() });
        let Some((url, outdated)) = found else {
            self.unusable.insert(path);
            return;
        };
        if outdated {
            self.renew(&path);
        }
        self.open.insert(path, url);
    }

    /// Where the bookmark of `path` leads, if that is still this very path,
    /// and whether macOS wants it to be made anew.
    fn find(&self, path: &str) -> Option<(Retained<NSURL>, bool)> {
        let (url, outdated) = resolve(&from_hex(self.saved.get(path)?)?)?;
        let found = PathBuf::from(url.path()?.to_string());
        let place = unmoved_place(Path::new(path))?;
        (crate::canonical_form(&found)? == place).then_some((url, outdated))
    }
}

fn create(path: &Path, read_only: bool) -> Option<Vec<u8>> {
    let mut options = NSURLBookmarkCreationOptions::empty();
    if is_sandboxed() {
        options |= NSURLBookmarkCreationOptions::WithSecurityScope;
        if read_only {
            options |= NSURLBookmarkCreationOptions::SecurityScopeAllowOnlyReadAccess;
        }
    }
    autoreleasepool(|_| {
        let name = NSString::from_str(path.to_str()?);
        let url = NSURL::fileURLWithPath_isDirectory(&name, path.is_dir());
        url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(
            options, None, None,
        )
        .map(|data| data.to_vec())
        .ok()
    })
}

fn resolve(bookmark: &[u8]) -> Option<(Retained<NSURL>, bool)> {
    // A server that is not connected must not hold up the start of the app.
    let mut options =
        NSURLBookmarkResolutionOptions::WithoutUI | NSURLBookmarkResolutionOptions::WithoutMounting;
    if is_sandboxed() {
        options |= NSURLBookmarkResolutionOptions::WithSecurityScope;
    }
    let mut outdated = Bool::NO;
    autoreleasepool(|_| {
        let data = NSData::with_bytes(bookmark);
        // SAFETY: `outdated` is valid for the whole call.
        unsafe {
            NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
                &data,
                options,
                None,
                &mut outdated,
            )
        }
        .ok()
    })
    .map(|url| (url, outdated.as_bool()))
}

/// Whether macOS lets the app read this file or list this folder.
fn can_open(path: &Path) -> bool {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        // Opening a pipe would wait for its other end.
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
        .is_ok()
}

fn is_read_only(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|metadata| metadata.permissions().readonly())
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(digits: &str) -> Option<Vec<u8>> {
    let digits = digits.as_bytes();
    if !digits.len().is_multiple_of(2) {
        return None;
    }
    let value = |digit: u8| char::from(digit).to_digit(16);
    digits
        .chunks_exact(2)
        .map(|pair| Some((value(pair[0])? * 16 + value(pair[1])?) as u8))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> (tempfile::TempDir, PathBuf) {
        let directory = tempfile::tempdir().expect("temp directory");
        let root = fs::canonicalize(directory.path()).unwrap();
        (directory, root)
    }

    fn text(path: &Path) -> String {
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn bytes_survive_as_digits() {
        let bytes: Vec<u8> = (0..=255).collect();
        assert_eq!(from_hex(&to_hex(&bytes)), Some(bytes));
        for wrong in ["0", "0g", "é"] {
            assert_eq!(from_hex(wrong), None, "{wrong}");
        }
    }

    #[test]
    fn keeps_one_for_each_stored_path_that_is_allowed() {
        let (_directory, root) = folder();
        let (one, two) = (root.join("one ünï.txt"), root.join("two.txt"));
        fs::write(&one, "1").unwrap();
        fs::write(&two, "2").unwrap();
        let (one, two, all) = (text(&one), text(&two), text(&root));
        let file = root.join("own").join("bookmarks.json");
        let again = || Bookmarks::read(file.clone());

        let mut bookmarks = again();
        bookmarks.keep(&[&one, &two, &all], |path| path != Path::new(&two));
        assert!(again().find(&one).is_some());
        assert!(again().find(&all).is_some());
        assert!(again().find(&two).is_none(), "never made without a grant");

        // Paths that are no longer remembered are forgotten here as well. One
        // that isn't granted at the moment keeps what it has.
        let kept = again().saved[&all].clone();
        bookmarks.keep(&[&all], |_| false);
        assert_eq!(again().saved.keys().collect::<Vec<_>>(), [&all]);
        assert_eq!(again().saved[&all], kept);

        fs::write(&file, "{ damaged").unwrap();
        assert!(again().saved.is_empty());
    }

    #[test]
    fn a_file_that_was_moved_is_not_followed() {
        let (_directory, root) = folder();
        let (file, moved) = (root.join("file.txt"), root.join("moved.txt"));
        fs::write(&file, "text").unwrap();
        let path = text(&file);
        let mut bookmarks = Bookmarks::read(root.join("bookmarks.json"));
        bookmarks.keep(&[&path], |_| true);

        fs::rename(&file, &moved).unwrap();
        assert!(bookmarks.find(&path).is_none());
        std::os::unix::fs::symlink(&moved, &file).unwrap();
        assert!(bookmarks.find(&path).is_none(), "nor through a link");

        // Chosen again by the user: a new one takes its place.
        fs::remove_file(&file).unwrap();
        fs::write(&file, "another").unwrap();
        bookmarks.unusable.insert(path.clone());
        bookmarks.keep(&[&path], |_| true);
        assert!(bookmarks.find(&path).is_some());
        assert!(bookmarks.unusable.is_empty());
    }

    #[test]
    fn a_file_replaced_by_another_program_is_still_found() {
        let (_directory, root) = folder();
        let file = root.join("file.txt");
        fs::write(&file, "old").unwrap();
        let path = text(&file);
        let mut bookmarks = Bookmarks::read(root.join("bookmarks.json"));
        bookmarks.keep(&[&path], |_| true);

        // Most programs save by renaming a new file over the old one.
        fs::write(root.join("new"), "new").unwrap();
        fs::rename(root.join("new"), &file).unwrap();
        assert!(bookmarks.find(&path).is_some());
    }
}
