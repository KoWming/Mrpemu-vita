//! `change_working_directory` must keep failing for ordinary missing paths while
//! still honouring the DSM drive-letter directories that real devices create on
//! demand (`a:`/`b:` map to `<mythroad>/.disk/<letter>/`).
use super::*;

fn temp_mythroad(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "skymrp-fs-chdir-{}-{tag}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("mythroad")).unwrap();
    dir
}

fn filesystem(tag: &str) -> (Fs, std::path::PathBuf) {
    let dir = temp_mythroad(tag);
    let (fs, _mrp_guest_path) = Fs::new(&dir.join("mythroad/demo.mrp"));
    (fs, dir)
}

#[test]
fn dsm_drive_directory_aliases_the_library_root() {
    let dir = temp_mythroad("a-drive");
    std::fs::write(dir.join("mythroad/demo.mrp"), b"MRP").unwrap();
    let (mut fs, _mrp_guest_path) = Fs::new(&dir.join("mythroad/demo.mrp"));

    // Launchers chdir into a drive before enumerating it. The drive folder has
    // to show the real library, otherwise the application list comes up empty.
    let target = GuestPathBuf::from("/mythroad/.disk/a/mythroad".to_string());
    fs.change_working_directory(&target)
        .expect("a: drive directory must be enterable");
    assert_eq!(fs.working_directory.as_str(), "/mythroad/.disk/a/mythroad");

    let entry = GuestPath::new("demo.mrp");
    assert!(
        fs.exists(&entry),
        "files of the library must be visible through the drive"
    );

    let drive_view = GuestPath::new("/mythroad/.disk/a/mythroad/demo.mrp");
    assert!(fs.exists(&drive_view));

    // The drive root itself resolves onto the library as well.
    let drive_root = GuestPathBuf::from("/mythroad/.disk/b".to_string());
    fs.change_working_directory(&drive_root)
        .expect("b: drive root must be enterable");
    assert!(fs.exists(&GuestPath::new("/mythroad/.disk/b/demo.mrp")));
}

#[test]
fn unrelated_missing_directory_still_fails() {
    let (mut fs, dir) = filesystem("missing");

    assert!(fs
        .change_working_directory(&GuestPathBuf::from("/mythroad/nope".to_string()))
        .is_err());
    assert!(!dir.join("mythroad/nope").exists());
    assert_eq!(fs.working_directory.as_str(), "/mythroad");
}

#[test]
fn disk_subdirectory_that_is_not_a_drive_letter_still_fails() {
    let (mut fs, dir) = filesystem("not-a-drive");

    assert!(fs
        .change_working_directory(&GuestPathBuf::from("/mythroad/.disk/ab/mythroad".to_string()))
        .is_err());
    assert!(!dir.join("mythroad/.disk/ab").exists());
}

#[test]
fn emulated_drive_paths_collapse_onto_the_library_root() {
    let drive_root = GuestPath::new("/mythroad/.disk/b/mythroad");
    assert_eq!(resolve_path(&drive_root, None), vec!["mythroad"]);

    let drive_entry = GuestPath::new("/mythroad/.disk/b/mythroad/game.mrp");
    assert_eq!(resolve_path(&drive_entry, None), vec!["mythroad", "game.mrp"]);

    let drive_relative = GuestPath::new("/mythroad/.disk/a/save.dat");
    assert_eq!(resolve_path(&drive_relative, None), vec!["mythroad", "save.dat"]);

    let name = GuestPath::new("game.mrp");
    let cwd = GuestPath::new("/mythroad/.disk/a/mythroad");
    assert_eq!(resolve_path(&name, Some(&cwd)), vec!["mythroad", "game.mrp"]);

    let ordinary = GuestPath::new("/mythroad/plain.mrp");
    assert_eq!(resolve_path(&ordinary, None), vec!["mythroad", "plain.mrp"]);
}
