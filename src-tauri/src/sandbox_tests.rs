//! Runs the app's own commands in the real macOS App Sandbox, without a window.
//!
//! The test puts a copy of this very test program into an app bundle, signs it
//! for the sandbox and starts it twice, like an app that is quit and opened
//! again. The first time it is given access to single files the way the Open
//! and Save panels give it: with a token for each. The second time it only has
//! what it kept.
//!
//! macOS makes a container for the test app in ~/Library/Containers and lets
//! nobody else delete it, so this runs only when asked for:
//!
//!     cargo test --lib -- --ignored --nocapture in_the_app_sandbox

use super::*;
use std::ffi::{c_char, CStr, CString};
use std::path::Path;
use std::process::Command;

const STEP: &str = "ZITEXT_SANDBOX_TEST_STEP";
const PLACE: &str = "ZITEXT_SANDBOX_TEST_FOLDER";
const TOKENS: &str = "ZITEXT_SANDBOX_TEST_TOKENS";
const NAME: &str = "sandbox_tests::commands_work_in_the_app_sandbox";
const MANY: usize = 100;
/// Files that exist before the app is started. The user chooses each of them.
const OLD: [&str; 6] = [
    "opened.txt",
    "locked.txt",
    "unlocked.txt",
    "replaced.txt",
    "moved.txt",
    "old.log",
];
/// Files that the app makes, at names the user chose.
const NEW: [&str; 3] = ["new.txt", "new.log", "failed.txt"];

extern "C" {
    fn sandbox_extension_issue_file(
        class: *const c_char,
        path: *const c_char,
        flags: u32,
    ) -> *mut c_char;
    fn sandbox_extension_consume(token: *const c_char) -> i64;
}

/// What a panel passes to the app for the file that was chosen in it.
fn token_for(path: &Path) -> String {
    let path = CString::new(path.to_str().unwrap()).unwrap();
    let class = c"com.apple.app-sandbox.read-write";
    // SAFETY: two NUL-terminated strings; the answer is one as well, or null.
    unsafe {
        let token = sandbox_extension_issue_file(class.as_ptr(), path.as_ptr(), 0);
        assert!(!token.is_null(), "no token for {path:?}");
        CStr::from_ptr(token).to_str().unwrap().to_string()
    }
}

fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

fn run(command: &mut Command) {
    let output = command.output().unwrap();
    print!("{}", String::from_utf8_lossy(&output.stdout));
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{command:?}: {errors}");
}

#[test]
#[ignore = "leaves an app container behind; see the top of this file"]
fn commands_work_in_the_app_sandbox() {
    match std::env::var(STEP).as_deref() {
        Ok("first") => return first_run(&PathBuf::from(std::env::var_os(PLACE).unwrap())),
        Ok("second") => return second_run(&PathBuf::from(std::env::var_os(PLACE).unwrap())),
        _ => {}
    }

    let directory = tempfile::tempdir().unwrap();
    let place = directory.path().canonicalize().unwrap();
    let program = bundle(&place);
    let project = place.join("project");
    fs::create_dir(&project).unwrap();
    for number in 0..MANY {
        fs::write(project.join(format!("{number}.txt")), "inside").unwrap();
    }
    let mut chosen = vec![project];
    chosen.extend(NEW.map(|name| place.join(name)));
    for name in OLD {
        fs::write(place.join(name), "a longer text from before\n").unwrap();
        chosen.push(place.join(name));
    }
    set_mode(&place.join("locked.txt"), 0o440);
    set_mode(&place.join("unlocked.txt"), 0o440);
    fs::write(place.join("private.txt"), "never chosen").unwrap();
    let tokens: Vec<String> = chosen.iter().map(|path| token_for(path)).collect();

    let start = |step: &str, tokens: &str| {
        run(Command::new(&program)
            .args(["--exact", NAME, "--ignored", "--nocapture"])
            .env(STEP, step)
            .env(PLACE, &place)
            .env(TOKENS, tokens))
    };
    start("first", &tokens.join("\n"));
    assert_eq!(fs::read(place.join("new.txt")).unwrap(), b"saved as");
    assert_eq!(fs::read(place.join("opened.txt")).unwrap(), b"saved");
    assert_eq!(fs::read(place.join("locked.txt")).unwrap(), b"replaced");
    let mode =
        std::os::unix::fs::MetadataExt::mode(&fs::metadata(place.join("locked.txt")).unwrap());
    assert_eq!(mode & 0o777, 0o440);
    for name in ["new.log", "old.log"] {
        assert_eq!(fs::read(place.join(name)).unwrap(), b"inside", "{name}");
    }

    // macOS marks files made by a sandboxed app like downloads, which keeps
    // scripts from being opened. An entitlement prevents it.
    for name in ["new.txt", "opened.txt", "locked.txt", "new.log", "old.log"] {
        let marks = Command::new("/usr/bin/xattr")
            .arg(place.join(name))
            .output();
        let marks = String::from_utf8(marks.unwrap().stdout).unwrap();
        assert!(!marks.contains("com.apple.quarantine"), "{name}: {marks}");
    }

    // Another program saves one file and moves the other while the app is closed.
    fs::write(place.join("temp"), "theirs").unwrap();
    fs::rename(place.join("temp"), place.join("replaced.txt")).unwrap();
    fs::rename(place.join("moved.txt"), place.join("elsewhere.txt")).unwrap();
    start("second", "");
    assert_eq!(fs::read(place.join("opened.txt")).unwrap(), b"saved again");
    assert_eq!(fs::read(place.join("replaced.txt")).unwrap(), b"ours");
    assert_eq!(fs::read(place.join("project/new.txt")).unwrap(), b"made");
}

/// This program as an app that asks for the sandbox. Its identifier depends on
/// what is in it: macOS asks the user before it lets a changed app use the
/// container of an earlier one.
fn bundle(place: &Path) -> PathBuf {
    let own = std::env::current_exe().unwrap();
    let entitlements = concat!(env!("CARGO_MANIFEST_DIR"), "/entitlements.appstore.plist");
    let hash = content_hash(&[fs::read(&own).unwrap(), fs::read(entitlements).unwrap()].concat());
    let contents = place.join("Test.app").join("Contents");
    let program = contents.join("MacOS").join("test");
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::copy(&own, &program).unwrap();
    let info = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict>\
         <key>CFBundleIdentifier</key><string>com.zitrino.zitext.sandboxtest.{}</string>\
         <key>CFBundleExecutable</key><string>test</string>\
         <key>CFBundlePackageType</key><string>APPL</string></dict></plist>",
        &hash[..8]
    );
    fs::write(contents.join("Info.plist"), info).unwrap();
    run(Command::new("/usr/bin/codesign")
        .args(["--force", "--sign", "-", "--options", "runtime"])
        .args(["--entitlements", entitlements])
        .arg(place.join("Test.app")));
    program
}

fn own_folder() -> PathBuf {
    let folder = dirs::config_dir().unwrap().join("com.zitrino.zitext");
    assert!(folder.to_string_lossy().contains("/Library/Containers/"));
    save::keep_copies_in(folder.join("backups"));
    folder
}

fn read(path: &Path) -> Result<String, String> {
    let read = tauri::async_runtime::block_on(read_file_content(clean_path(path.into())));
    read.map(|file| file.content)
}

/// Saves like the editor: over the version it has seen, if there is one.
fn write(path: &Path, text: &str) {
    let seen = tauri::async_runtime::block_on(read_file_content(clean_path(path.into()))).ok();
    write_file_content_sync(
        authorize_path(path.to_str().unwrap()).unwrap(),
        text.to_string(),
        None,
        seen.as_ref().map(|file| file.modified),
        seen.as_ref().map(|file| file.size),
        seen.map(|file| file.hash),
        true,
    )
    .unwrap();
}

fn many(place: &Path) -> Vec<PathBuf> {
    let file = |number| place.join(format!("project/{number}.txt"));
    (0..MANY).map(file).collect()
}

fn first_run(place: &Path) {
    assert!(bookmarks::is_sandboxed());
    let folder = own_folder();
    let opened = place.join("opened.txt");
    assert!(fs::read(&opened).is_err(), "readable before it was chosen");
    for token in std::env::var(TOKENS).unwrap().lines() {
        let token = CString::new(token).unwrap();
        // SAFETY: a NUL-terminated string.
        assert!(unsafe { sandbox_extension_consume(token.as_ptr()) } > 0);
    }
    assert!(fs::read(place.join("private.txt")).is_err());
    grant_folder(&place.join("project"));
    for name in OLD.iter().chain(&NEW) {
        grant_file(&place.join(name));
    }

    write(&opened, "saved");
    write(&place.join("locked.txt"), "replaced");
    write(&place.join("new.txt"), "saved as");
    assert_eq!(read(&place.join("new.txt")).unwrap(), "saved as");

    let log = clean_path(place.join("project/0.txt"));
    let log = tauri::async_runtime::block_on(large_file::large_file_open(log)).unwrap();
    for name in ["new.log", "old.log"] {
        let out = clean_path(place.join(name));
        let all = large_file::ExportSelection::All;
        // On this thread, which is the one that knows `own_folder`.
        large_file::export_sync(log.id, &out, all).unwrap();
        assert_eq!(read(&place.join(name)).unwrap(), "inside", "{name}");
    }

    // A save that fails takes the file it made away again.
    let failed = place.join("failed.txt");
    let folder_of_it = save::DocumentFolder::open(&failed, |_| true).unwrap();
    let unfinished = folder_of_it.create_temp_or_document(false).unwrap();
    assert!(failed.exists());
    drop(unfinished);
    assert!(!failed.exists());

    // The reason for RENAME_NEEDS_FOLDER.
    rename_granted_file(&opened, &place.join("renamed.txt"), true).unwrap_err();
    let (inside, renamed) = (place.join("project/0.txt"), place.join("project/x.txt"));
    rename_granted_file(&inside, &renamed, false).unwrap();
    rename_granted_file(&renamed, &inside, false).unwrap();

    // What the settings would remember.
    let stored: Vec<PathBuf> = OLD
        .iter()
        .chain(&["new.txt"])
        .map(|name| place.join(name))
        .chain([place.join("project"), place.join("private.txt")])
        .chain(many(place))
        .collect();
    let stored: Vec<&str> = stored.iter().map(|path| path.to_str().unwrap()).collect();
    let file = folder.join("bookmarks.json");
    let _ = fs::remove_file(&file);
    bookmarks::load(file.clone());
    let started = std::time::Instant::now();
    bookmarks::keep(&stored, is_authorized);
    println!(
        "making {} bookmarks took {:?}, {} bytes",
        stored.len(),
        started.elapsed(),
        fs::metadata(&file).unwrap().len()
    );
    let started = std::time::Instant::now();
    bookmarks::keep(&stored, is_authorized);
    println!("nothing new: {:?}", started.elapsed());
    set_mode(&place.join("unlocked.txt"), 0o640);
    bookmarks::keep(&stored, is_authorized);
}

fn second_run(place: &Path) {
    let folder = own_folder();
    let opened = place.join("opened.txt");
    assert!(fs::read(&opened).is_err(), "still readable");
    // The Recent Files menu leaves out files that are gone. It is made before
    // the app has access to any of them again.
    let recent = |names: &[&str]| -> Vec<String> {
        let paths = names.iter().map(|name| clean_path(place.join(name)));
        paths.collect()
    };
    let shown = existing_recent_files(recent(&["opened.txt", "moved.txt", "new.txt"]));
    let shown = tauri::async_runtime::block_on(shown);
    assert_eq!(shown, recent(&["opened.txt", "new.txt"]));
    bookmarks::load(folder.join("bookmarks.json"));

    // Files of the project, before the project itself is open again.
    let started = std::time::Instant::now();
    for path in many(place) {
        assert!(grant_stored_file(&path));
    }
    println!("opening {MANY} files again took {:?}", started.elapsed());
    assert_eq!(read(&place.join("project/7.txt")).unwrap(), "inside");
    assert!(fs::read_dir(place.join("project")).is_err());

    assert!(grant_stored_file(&opened));
    assert!(grant_stored_file(&opened), "asked for twice");
    assert_eq!(read(&opened).unwrap(), "saved");
    write(&opened, "saved again");

    // Read-only files can still be read, but no longer be replaced.
    let locked = place.join("locked.txt");
    assert!(grant_stored_file(&locked), "locked.txt");
    assert_eq!(read(&locked).unwrap(), "replaced");
    let error = atomic_write_file(&locked, b"more", None).unwrap_err();
    println!("saving a read-only file again: {error}");
    assert_eq!(read(&locked).unwrap(), "replaced");

    // One that became writable while the app was still open is not limited.
    let unlocked = place.join("unlocked.txt");
    assert!(grant_stored_file(&unlocked));
    write(&unlocked, "still writable");

    let replaced = place.join("replaced.txt");
    assert!(grant_stored_file(&replaced));
    assert_eq!(read(&replaced).unwrap(), "theirs");
    write(&replaced, "ours");

    assert!(grant_stored_folder(&place.join("project")));
    assert_eq!(fs::read_dir(place.join("project")).unwrap().count(), MANY);
    write(&place.join("project/new.txt"), "made");

    for name in ["private.txt", "moved.txt", "elsewhere.txt"] {
        let path = place.join(name);
        assert!(!grant_stored_file(&path), "{name}");
        assert!(read(&path).is_err(), "{name}");
    }
}
