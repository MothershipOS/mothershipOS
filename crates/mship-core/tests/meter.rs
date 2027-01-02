//! [`mship_core::meter`] from outside, as mothershipd and the home use it.

use std::os::unix::fs::MetadataExt;

use mship_core::meter::*;

#[test]
fn the_numbers_in_the_kernels_files() {
    assert_eq!(idle(b"12345.67 98765.43\n"), Some(9876543));
    assert_eq!(idle(b"1.00 0.05\n"), Some(5));
    assert_eq!((idle(b""), idle(b"1.00"), idle(b"1.00 7"), idle(b"1.00 7.")), (None, None, None, None));
    assert_eq!(memory(b"MemTotal:        7654321 kB\nMemFree:  12 kB\nMemAvailable:    4000000 kB\n"), Some((7654321, 4000000)));
    assert_eq!(memory(b"MemTotal: 1 kB\n"), None);
    assert_eq!(after(b"usage_usec 5\nuser_usec 3\n", b"usage_usec ").and_then(number), Some(5));
    assert_eq!(number(b"99999999999999999999999"), None);
}

#[test]
fn only_clients_of_the_phones_gpu_count() {
    let info = b"pos:\t0\nflags:\t02\ndrm-driver:\tmsm\ndrm-client-id:\t34\ndrm-engine-gpu:\t1500 ns\ndrm-cycles-gpu:\t7\n";
    assert_eq!(client(info), Some((34, 1500)));
    assert_eq!(client(b"drm-driver:\tmsm\ndrm-client-id:\t3\n"), Some((3, 0)));
    assert_eq!(client(b"drm-driver:\tvirtio_gpu\ndrm-client-id:\t1\n"), None);
    assert_eq!(client(b"pos:\t0\n"), None);
}

#[test]
fn a_rate_is_taken_over_a_tenth_of_a_second() {
    let mut r = Rate::new(0.1, 0.5);
    // a counter in steps of 10, read 30 times a second while it grows by 400 a second
    let at = |i: i32| i as f64 / 30.0;
    let all: Vec<Option<f64>> = (0..30).map(|i| r.push(at(i), (at(i) * 40.0 + 1e-6) as u64 * 10)).collect();
    assert_eq!(all[..3], [None; 3]);
    assert!(all[3..].iter().all(|v| v.is_some_and(|v| (v - 400.0).abs() <= 101.0)), "{all:?}");
    let mean = all[3..].iter().flatten().sum::<f64>() / 27.0;
    assert!((mean - 400.0).abs() < 15.0, "{mean}");
}

#[test]
fn a_pause_or_a_counter_that_begins_again_gives_no_rate() {
    let mut r = Rate::new(0.1, 0.5);
    let near = |r: Option<f64>| r.map(|r| r.round());
    assert_eq!((r.push(0.0, 100), near(r.push(0.2, 120))), (None, Some(100.0)));
    assert_eq!((r.push(1.0, 900), near(r.push(1.2, 920))), (None, Some(100.0)));
    assert_eq!((r.push(1.4, 5), near(r.push(1.6, 25))), (None, Some(100.0)));
    r.clear();
    assert_eq!(r.push(1.7, 30), None);
}

fn counted(n: u64) -> Counted {
    let mut vms = [(0, 0); VMS];
    vms[0] = (key("android"), n * 3);
    Counted { at: n, gpu: n * 2, video: n + 7, vms }
}

#[test]
fn what_mothershipd_counts_arrives_in_order_and_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter");
    assert!(Counters::open(&path).is_none());
    let mut w = Writer::create(&path, None).unwrap();
    assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o640);
    w.push(&counted(1));
    let mut r = Counters::open(&path).unwrap();
    assert_eq!(r.next(), None); // from before
    (2..5).for_each(|n| w.push(&counted(n)));
    assert_eq!([r.next(), r.next(), r.next(), r.next()], [Some(counted(2)), Some(counted(3)), Some(counted(4)), None]);
    // a reader that slept gets what is still there
    (5..200).for_each(|n| w.push(&counted(n)));
    let got: Vec<u64> = std::iter::from_fn(|| r.next()).map(|c| c.at).collect();
    assert_eq!((got.first(), got.last(), got.len()), (Some(&170), Some(&199), 30));
    assert_eq!((counted(9).vm(key("android")), counted(9).vm(key("other"))), (Some(27), None));
    // the next one is another file under the same name, and nothing stays when it ends
    assert!(r.current(&path));
    drop(w);
    assert!(!path.exists());
    let _second = Writer::create(&path, None).unwrap();
    assert!(!r.current(&path));
    assert_eq!(r.next(), None);
}

#[test]
fn another_file_is_not_taken_for_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter");
    let real = dir.path().join("real");
    let _w = Writer::create(&real, None).unwrap();
    std::fs::write(&path, [0; 100]).unwrap();
    assert!(Counters::open(&path).is_none());
    let long = std::fs::metadata(&real).unwrap().len() as usize;
    std::fs::write(&path, vec![0; long]).unwrap();
    assert!(Counters::open(&path).is_none());
}

#[test]
fn a_reading_is_never_half_of_one_and_half_of_another() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("meter");
    let mut w = Writer::create(&path, None).unwrap();
    let mut r = Counters::open(&path).unwrap();
    std::thread::scope(|s| {
        s.spawn(move || {
            (1..=100_000).for_each(|n| w.push(&counted(n)));
            w
        });
        let mut last = 0;
        while last < 100_000 {
            while let Some(c) = r.next() {
                assert!(c.at > last);
                last = c.at;
                assert_eq!(c, counted(last));
            }
        }
    });
}

#[test]
fn a_file_is_read_anew_each_time_and_a_long_one_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("n");
    std::fs::write(&path, "12 kHz\n").unwrap();
    let s = Source::open(&path).unwrap();
    assert_eq!((s.number(), s.number()), (Some(12), Some(12)));
    std::fs::write(&path, "").unwrap();
    assert!(s.number().is_none() && s.read(&mut [0; 9]).is_none());
    std::fs::write(&path, vec![b'7'; 10_000]).unwrap();
    assert_eq!(s.all(&mut [0; 20_000]).map(<[u8]>::len), Some(10_000));
    assert_eq!(s.all(&mut [0; 5000]).map(<[u8]>::len), Some(5000));
    assert!(Source::open(dir.path().join("none")).is_none());
    // the kernel's own
    assert!(Source::open("/proc/uptime").unwrap().read(&mut [0; 64]).and_then(idle).is_some());
    assert!(Source::open("/proc/meminfo").unwrap().read(&mut [0; 4096]).and_then(memory).is_some());
}
