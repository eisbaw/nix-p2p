#[path = "../../../daemon-core/src/narinfo_cache/bounded.rs"]
mod bounded;
use cap_fs_ext::{FollowSymlinks, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions, OpenOptionsExt},
};
use rustix::fs::{CWD, OFlags, RenameFlags, inotify, renameat_with};
use std::{fs, io, os::unix::fs::symlink, path::Path, time::Instant};

const NAME: &str = "0123456789abcdfghijklmnpqrsvwxyz.nic";

fn candidate(root: &Dir, path: &Path) -> io::Result<Option<Vec<u8>>> {
    let mut opts = OpenOptions::new();
    opts.read(true)
        .follow(FollowSymlinks::No)
        .custom_flags(OFlags::NONBLOCK.bits() as i32);
    bounded::read_open_file(root.open_with(path, &opts)?.into_std(), 4096)
}

#[test]
fn rejects_final_symlink_even_inside_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = Dir::open_ambient_dir(tmp.path(), ambient_authority()).unwrap();
    fs::write(tmp.path().join("regular"), b"cache").unwrap();
    rustix::fs::mkfifoat(CWD, tmp.path().join("fifo"), rustix::fs::Mode::RUSR).unwrap();
    assert!(candidate(&dir, Path::new("fifo")).is_err());
    symlink("regular", tmp.path().join(NAME)).unwrap();
    assert!(bounded::read_bounded(&tmp.path().join(NAME), 4096).is_err());
    assert!(
        candidate(&dir, Path::new(NAME)).is_err(),
        "followed a cache leaf"
    );
}

#[test]
fn traversal_nested_links_and_replacement() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("cache");
    let outside = tmp.path().join("outside");
    let sentinel = outside.join(NAME);
    fs::create_dir_all(root.join("stage")).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(&sentinel, b"sentinel").unwrap();
    fs::write(root.join("stage").join(NAME), b"inside").unwrap();
    symlink("../outside", root.join("redirect")).unwrap();
    symlink("redirect", root.join("outer")).unwrap();
    let dir = Dir::open_ambient_dir(&root, ambient_authority()).unwrap();
    let watch = inotify::init(inotify::CreateFlags::NONBLOCK).unwrap();
    inotify::add_watch(&watch, &sentinel, inotify::WatchFlags::ALL_EVENTS).unwrap();
    for parent in [Path::new("../outside"), Path::new("outer"), &outside] {
        let path = parent.join(NAME);
        assert!(candidate(&dir, &path).is_err());
        assert!(dir.write(&path, b"damage").is_err());
        assert!(dir.remove_file(&path).is_err());
    }
    let path = Path::new("stage").join(NAME);
    assert_eq!(candidate(&dir, &path).unwrap().unwrap(), b"inside");
    let swap = || {
        renameat_with(
            CWD,
            root.join("stage"),
            CWD,
            root.join("redirect"),
            RenameFlags::EXCHANGE,
        )
        .unwrap()
    };
    swap();
    assert!(candidate(&dir, &path).is_err());
    swap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            for _ in 0..2048 {
                swap();
            }
        });
        start.wait();
        for _ in 0..2048 {
            if let Ok(data) = candidate(&dir, &path) {
                assert_eq!(data.unwrap(), b"inside");
            }
        }
    });
    let mut buffer = [0; 4096];
    assert_eq!(
        rustix::io::read(&watch, &mut buffer[..]),
        Err(rustix::io::Errno::AGAIN),
        "outside sentinel accessed"
    );
    assert_eq!(fs::read(&sentinel).unwrap(), b"sentinel");
    assert!(
        rustix::io::read(&watch, &mut buffer[..]).unwrap() > 0,
        "inactive sentinel watch"
    );
}

#[test]
fn pin_through_root_replacement_and_compare_hot_reads() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    fs::create_dir(&root).unwrap();
    let link = tmp.path().join("managed");
    symlink(&root, &link).unwrap();
    let leaf = Path::new(NAME);
    let path = link.join(leaf);
    let dir = Dir::open_ambient_dir(&link, ambient_authority()).unwrap();
    fs::write(&path, [0; 4097]).unwrap();
    assert_eq!(candidate(&dir, leaf).unwrap(), None);
    fs::write(&path, b"cache").unwrap();
    for capability in [false, true] {
        let start = Instant::now();
        for _ in 0..5000 {
            let actual = if capability {
                candidate(&dir, leaf)
            } else {
                bounded::read_bounded(&path, 4096)
            };
            assert_eq!(actual.unwrap().unwrap(), b"cache");
        }
        println!(
            "capability={capability} ns/read={}",
            start.elapsed().as_nanos() / 5000
        );
    }
    fs::rename(&root, tmp.path().join("pinned")).unwrap();
    fs::create_dir(&root).unwrap();
    fs::write(&path, b"replacement").unwrap();
    assert_eq!(
        bounded::read_bounded(&path, 4096).unwrap().unwrap(),
        b"replacement"
    );
    assert_eq!(candidate(&dir, leaf).unwrap().unwrap(), b"cache");
}
