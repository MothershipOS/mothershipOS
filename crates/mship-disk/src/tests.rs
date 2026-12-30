//! Whatever is there at the start, the disk ends as declared. The disks are a few MiB, sparse.

use super::*;
use crate::gpt::Partition;

/// The shape of PixelOS's: the user's partitions, system images, one the guest needs empty.
const DISK: &str = r#"{"disk.img": {"partitions": [
    {"name": "misc", "mib": 1, "keep": true}, {"name": "frp", "mib": 1, "keep": true},
    {"name": "vbmeta_a", "mib": 1, "image": "vbmeta.img"}, {"name": "super", "mib": 2, "image": "super.img"},
    {"name": "metadata", "mib": 1, "keep": true}, {"name": "userdata", "mib": 3, "image": "userdata.img", "keep": true}]}}"#;

struct Vm(tempfile::TempDir);

impl Vm {
    fn new() -> Self {
        let v = Vm(tempfile::tempdir().unwrap());
        v.put("vbmeta.img", b"vbmeta 1");
        v.put("super.img", &[b"super 1".as_slice(), &[0; 5000], b"end"].concat());
        v.put("userdata.img", b"an empty userdata");
        v
    }
    fn dir(&self) -> &Path {
        self.0.path()
    }
    fn put(&self, f: &str, b: &[u8]) {
        std::fs::write(self.dir().join(f), b).unwrap();
    }
    fn bytes(&self) -> Vec<u8> {
        std::fs::read(self.dir().join("disk.img")).unwrap()
    }
    fn part(&self, name: &str) -> Vec<u8> {
        let p = self.table().into_iter().find(|p| p.name == name).unwrap();
        self.bytes()[p.offset() as usize..(p.offset() + p.size()) as usize].to_vec()
    }
    fn table(&self) -> Vec<Partition> {
        gpt::read(&mut File::open(self.dir().join("disk.img")).unwrap()).unwrap()
    }
    fn converge(&self) -> Result<()> {
        converge(self.dir(), &disk(), None, &|_| false)
    }
    /// a disk made some other way: (name, MiB), each partition full of its name; with room after the last, as old ones have
    fn by_hand(&self, parts: &[(&str, u64)]) {
        let mut at = S;
        let t: Vec<Partition> = parts.iter().map(|(n, mib)| {
            at += mib * S;
            Partition { name: n.to_string(), first: at - mib * S, last: at - 1 }
        }).collect();
        let mut f = File::create(self.dir().join("disk.img")).unwrap();
        f.set_len((at + S) * 512).unwrap();
        gpt::write(&mut f, at + S, &t).unwrap();
        for p in &t {
            f.seek(SeekFrom::Start(p.offset())).unwrap();
            f.write_all(&full(&p.name, p.size())).unwrap();
        }
    }
}

fn full(name: &str, size: u64) -> Vec<u8> {
    name.bytes().cycle().take(size as usize).collect()
}

fn disk() -> Disk {
    parse(&serde_json::from_str(DISK).unwrap()).unwrap().remove(0)
}

fn starts(b: &[u8], with: &[u8]) -> bool {
    b.starts_with(with) && b[with.len()..].iter().all(|b| *b == 0)
}

#[test]
fn every_start_ends_in_the_same_disk() {
    let fresh = Vm::new();
    fresh.converge().unwrap();
    check(fresh.dir(), &disk()).unwrap();
    assert!(starts(&fresh.part("userdata"), b"an empty userdata"));
    assert!(fresh.part("frp").iter().all(|b| *b == 0));
    let want = fresh.table();
    assert_eq!(want.iter().map(|p| (p.name.as_str(), p.first / S)).collect::<Vec<_>>(),
               [("misc", 1), ("frp", 2), ("vbmeta_a", 3), ("super", 4), ("metadata", 6), ("userdata", 7)]);

    let old: &[(&str, &[(&str, u64)])] = &[
        ("no frp, as the first packages made it", &[("misc", 1), ("vbmeta_a", 1), ("super", 2), ("userdata", 3), ("metadata", 1)]),
        ("frp last, as it was repaired by hand", &[("misc", 1), ("vbmeta_a", 1), ("super", 2), ("userdata", 3), ("metadata", 1), ("frp", 1)]),
        ("frp second, userdata before metadata", &[("misc", 1), ("frp", 1), ("vbmeta_a", 1), ("super", 2), ("userdata", 3), ("metadata", 1)]),
        ("an older, smaller super", &[("misc", 1), ("frp", 1), ("vbmeta_a", 1), ("super", 1), ("metadata", 1), ("userdata", 3)]),
        ("one the package doesn't know", &[("misc", 1), ("frp", 1), ("vbmeta_a", 1), ("super", 2), ("metadata", 1), ("userdata", 3), ("extra", 1)]),
        ("as declared", &[("misc", 1), ("frp", 1), ("vbmeta_a", 1), ("super", 2), ("metadata", 1), ("userdata", 3)]),
    ];
    for (what, parts) in old {
        let v = Vm::new();
        v.by_hand(parts);
        assert_eq!(check(v.dir(), &disk()).is_ok(), *what == "as declared", "{what}");
        v.converge().unwrap();
        check(v.dir(), &disk()).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(v.table(), want, "{what}");
        for p in ["misc", "metadata", "userdata"] {
            assert_eq!(v.part(p), full(p, v.part(p).len() as u64), "{what}: {p} is the user's");
        }
        assert!(starts(&v.part("vbmeta_a"), b"vbmeta 1"), "{what}: nothing of the old image is left");
        assert_eq!(v.part("super"), fresh.part("super"), "{what}");
        // again: nothing changes
        let before = v.bytes();
        v.converge().unwrap();
        assert!(v.bytes() == before, "{what}: a second run changed the disk");
    }
}

#[test]
fn a_cut_off_run_is_finished_by_the_next() {
    let v = Vm::new();
    // while the new disk was made: the old one is whole, the leftovers don't matter
    v.by_hand(&[("misc", 1), ("vbmeta_a", 1), ("super", 2), ("userdata", 3), ("metadata", 1)]);
    v.put("disk.img.new", b"half a disk");
    v.put("disk.img.part", b"half a userdata");
    v.converge().unwrap();
    assert_eq!(v.part("userdata"), full("userdata", 3 << 20));
    assert!(!v.dir().join("disk.img.new").exists() && !v.dir().join("disk.img.part").exists());
    // while an image was written in place
    let good = v.bytes();
    let p = v.table().into_iter().find(|p| p.name == "super").unwrap();
    let mut f = File::options().write(true).open(v.dir().join("disk.img")).unwrap();
    f.seek(SeekFrom::Start(p.offset() + 100)).unwrap();
    f.write_all(&[7; 9000]).unwrap();
    v.converge().unwrap();
    assert!(v.bytes() == good);
}

#[test]
fn an_image_the_disk_has_is_not_written_again() {
    let v = Vm::new();
    v.converge().unwrap();
    v.put("vbmeta.img", b"vbmeta 2");
    v.put("super.img", b"super 2");
    converge(v.dir(), &disk(), None, &|p| p == "super").unwrap();
    assert!(starts(&v.part("vbmeta_a"), b"vbmeta 2"));
    assert!(v.part("super").starts_with(b"super 1"));
}

#[test]
fn what_would_lose_data_changes_nothing() {
    let v = Vm::new();
    v.converge().unwrap();
    let before = v.bytes();
    v.put("super.img", &vec![1; (2 << 20) + 1]);
    assert!(format!("{:#}", v.converge().unwrap_err()).contains("does not fit"));
    assert!(v.bytes() == before);
    // the user's data larger than its partition
    let v = Vm::new();
    v.by_hand(&[("misc", 1), ("metadata", 2), ("userdata", 3)]);
    let before = v.bytes();
    assert!(format!("{:#}", v.converge().unwrap_err()).contains("would not fit"));
    // no table: whose data it is can't be told
    assert!(v.bytes() == before);
    v.put("disk.img", &[9; 8192]);
    assert!(format!("{:#}", v.converge().unwrap_err()).contains("can't be read"));
    assert_eq!(v.bytes(), [9; 8192]);
}

#[test]
fn what_differs_is_named() {
    let v = Vm::new();
    let e = |v: &Vm| format!("{:#}", check(v.dir(), &disk()).unwrap_err());
    assert_eq!(e(&v), "disk.img is not there");
    v.by_hand(&[("misc", 1), ("vbmeta_a", 1), ("super", 2), ("userdata", 3), ("metadata", 1)]);
    assert_eq!(e(&v), "disk.img has no partition frp");
    v.converge().unwrap();
    File::options().write(true).open(v.dir().join("disk.img")).unwrap().set_len(20 << 20).unwrap();
    assert!(e(&v).contains("size"));
    // a table the guest wrote to break the reader
    let mut b = v.bytes();
    b[512 + 12..512 + 16].copy_from_slice(&u32::MAX.to_le_bytes());
    v.put("disk.img", &b);
    assert!(e(&v).contains("another shape"));
}

/// The size of the partition that can grow is the user's; the others don't move.
#[test]
fn a_grown_partition_keeps_its_size() {
    let mut d = disk();
    let Kind::Parts(p) = &mut d.kind else { unreachable!() };
    p.last_mut().unwrap().grow = true;
    let v = Vm::new();
    v.by_hand(&[("misc", 1), ("userdata", 5), ("metadata", 1)]);
    converge(v.dir(), &d, None, &|_| false).unwrap();
    check(v.dir(), &d).unwrap();
    assert_eq!(v.part("userdata"), full("userdata", 5 << 20));
    assert_eq!(v.table()[5].first, 7 * S);
}

#[test]
fn a_whole_disk_only_grows() {
    let d = parse(&serde_json::json!({"hdd.raw": {"min_gib": 1}})).unwrap().remove(0);
    let v = Vm::new();
    assert!(format!("{:#}", converge(v.dir(), &d, None, &|_| false).unwrap_err()).contains("brings no hdd.raw"));
    v.put("hdd.raw", b"a system");
    assert!(check(v.dir(), &d).is_err());
    converge(v.dir(), &d, None, &|_| false).unwrap();
    check(v.dir(), &d).unwrap();
    let len = || std::fs::metadata(v.dir().join("hdd.raw")).unwrap().len();
    assert_eq!(len(), 1 << 30);
    converge(v.dir(), &d, Some(2), &|_| false).unwrap();
    converge(v.dir(), &d, None, &|_| false).unwrap();
    assert_eq!(len(), 2 << 30);
}

#[test]
fn declarations_that_make_no_sense_are_refused() {
    let bad = |s: &str| assert!(parse(&serde_json::from_str(s).unwrap()).is_err(), "{s}");
    bad("null");
    bad("{}");
    bad(r#"{"../disk.img": {}}"#);
    bad(r#"{"d": {"partitions": []}}"#);
    bad(r#"{"d": {"partitions": [{"name": "a"}]}}"#);
    bad(r#"{"d": {"partitions": [{"name": "a", "mib": 1}, {"name": "a", "mib": 1}]}}"#);
    bad(r#"{"d": {"partitions": [{"name": "a", "mib": 1, "image": "/etc/passwd"}]}}"#);
    bad(r#"{"d": {"partitions": [{"name": "a", "mib": 1, "image": "i", "keep": true, "grow": "f2fs"}, {"name": "b", "mib": 1}]}}"#);
    bad(r#"{"d": {"partitions": [{"name": "a", "mib": 1, "image": "i", "keep": true, "grow": "ntfs"}]}}"#);
}
