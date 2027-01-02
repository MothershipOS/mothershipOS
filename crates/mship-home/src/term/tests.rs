//! Real programs at a real terminal device: only /bin/sh and what every system has.

use std::time::Duration;

use super::*;

const SIZE: Size = Size { cols: 40, rows: 10, cell: (12, 24) };

fn sh(script: &'static str) -> Handle {
    let h = Handle::new(Source::Command(Box::new(move || {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]).env("PS1", "$ ");
        environment(&mut c, Path::new("/nowhere"));
        c
    })));
    h.open();
    h.resize(SIZE);
    h
}

/// As the backend's event loop does it. How often it was woken; at most `s` seconds.
fn turn(h: &Handle, s: f64, until: impl Fn(&Handle) -> bool) -> usize {
    let (start, mut woken) = (Instant::now(), 0);
    while !until(h) {
        let left = s - start.elapsed().as_secs_f64();
        assert!(left > 0.0, "not in time; the screen has {:?}", text(h));
        let mut p = h.poll();
        let wait = h.due().unwrap_or(left).min(left);
        unsafe { libc::poll(p.as_mut_ptr(), 2, (wait * 1e3).ceil() as i32) };
        h.ready();
        woken += 1;
    }
    woken
}

fn text(h: &Handle) -> String {
    let v = h.view(&Theme::default().terminal);
    let rows = v.cells.cells.chunks(v.cells.cols).map(|r| r.iter().map(|c| c.c).collect::<String>().trim_end().to_string());
    rows.collect::<Vec<_>>().join("\n").trim_end().to_string()
}

fn pid(h: &Handle) -> i32 {
    match &h.0.borrow().run {
        Run::Shell(p) => p.pid() as i32,
        _ => 0,
    }
}

fn open_files() -> Vec<PathBuf> {
    let ours = |p: &PathBuf| p.to_string_lossy().contains("pt");
    std::fs::read_dir("/proc/self/fd").unwrap().flatten().filter_map(|e| std::fs::read_link(e.path()).ok()).filter(ours).collect()
}

fn gone(pid: i32) -> bool {
    // a zombie still has its folder
    !Path::new(&format!("/proc/{pid}")).exists()
}

fn wait(what: &str, f: impl Fn() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed().as_secs() < 10, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_program_has_a_terminal_of_our_size_and_our_environment() {
    let h = sh("tty >/dev/null && echo tty; stty size; echo $TERM $COLORTERM ${COLUMNS:-none}; ls /proc/self/fd | tr '\\n' ' '; echo; sleep 9");
    turn(&h, 10.0, |h| text(h).lines().count() >= 4);
    let t = text(&h);
    let lines: Vec<&str> = t.lines().collect();
    assert_eq!(lines[..3], ["tty", "10 40", "xterm-256color truecolor none"]);
    // its three files and the folder `ls` reads: nothing of ours
    assert_eq!(lines[3], "0 1 2 3");
}

#[test]
fn what_is_typed_arrives_and_a_new_size_is_told() {
    let h = sh("trap 'stty size' WINCH; while read l; do echo \"got $l\"; done; echo over; sleep 9");
    turn(&h, 10.0, |h| {
        // the trap is set once it answers
        if text(h).is_empty() {
            h.stroke(&Stroke::text("a", Default::default()));
            h.stroke(&Stroke::key(Key::Enter, Default::default()));
        }
        text(h).contains("got a")
    });
    h.resize(Size { cols: 30, rows: 8, ..SIZE });
    h.stroke(&Stroke::key(Key::Enter, Default::default()));
    turn(&h, 10.0, |h| text(h).contains("8 30"));
    h.stroke(&Stroke::text("d", crate::input::Mods { ctrl: true, ..Default::default() }));
    turn(&h, 10.0, |h| text(h).contains("over"));
}

#[test]
fn exit_ends_it_after_the_last_word_and_the_next_page_gets_a_new_one() {
    let h = sh("echo bye; exit 0");
    turn(&h, 10.0, |h| h.ended().is_some());
    assert_eq!((h.ended(), text(&h).as_str()), (Some(None), "bye"));
    h.open();
    assert!(h.ended().is_none() && text(&h).is_empty());
    h.resize(SIZE);
    turn(&h, 10.0, |h| h.ended().is_some());
}

#[test]
fn a_shell_that_can_not_be_is_told_in_words() {
    let h = Handle::new(Source::Command(Box::new(|| Command::new("/nowhere/sh"))));
    h.open();
    h.resize(SIZE);
    assert!(h.ended().unwrap().unwrap().starts_with("The shell /nowhere/sh doesn't start: "));
    // one that was used ends as its last command did: nothing to tell
    let h = sh("read x; exit 3");
    h.stroke(&Stroke::key(Key::Enter, Default::default()));
    turn(&h, 10.0, |h| h.ended().is_some());
    assert_eq!(h.ended(), Some(None));
    let h = sh("exit 3");
    turn(&h, 10.0, |h| h.ended().is_some());
    assert_eq!(h.ended().unwrap().unwrap(), "The shell ended, with the error 3");
}

#[test]
fn what_it_left_behind_does_not_keep_it_open() {
    let h = sh("sleep 30 & echo on; exit 0");
    turn(&h, 10.0, |h| h.ended().is_some());
}

#[test]
fn a_page_that_is_left_reads_on_without_a_picture() {
    let h = sh("read x; echo one; read x; echo two; read x");
    h.look_away();
    let enter = || _ = h.stroke(&Stroke::key(Key::Enter, Default::default()));
    enter();
    // nobody looks: what comes is read, and nobody is told
    let start = Instant::now();
    while start.elapsed().as_millis() < 300 {
        let mut p = h.poll();
        unsafe { libc::poll(p.as_mut_ptr(), 2, 20) };
        assert!(!h.ready());
    }
    // still the same shell, and it says nothing: nobody is woken
    let mut p = h.poll();
    assert_eq!(unsafe { libc::poll(p.as_mut_ptr(), 2, 100) }, 0);
    h.open();
    assert!(text(&h).contains("one"));
    enter();
    turn(&h, 10.0, |h| text(h).contains("two"));
}

#[test]
fn a_flood_leaves_time_for_the_screen_and_no_memory_behind() {
    let memory = || {
        let s = std::fs::read_to_string("/proc/self/status").unwrap();
        s.lines().find_map(|l| l.strip_prefix("VmRSS:")?.trim().strip_suffix(" kB")?.parse::<u64>().ok()).unwrap() / 1024
    };
    let before = memory();
    // 100 MB, MSHIP_FLOOD=1 cargo test a_flood -- --nocapture: 14 s without optimizing
    let much = std::env::var_os("MSHIP_FLOOD").is_some();
    let h = sh(if much { "yes 'a line of a flood, like any other' | head -c 100000000; echo; echo done; sleep 9" } else { "yes 'a line of a flood, like any other' | head -c 8000000; echo; echo done; sleep 9" });
    // what this thread computes: a busy machine takes the CPU away in between, and that isn't the terminal's time
    let computed = || {
        let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut t) };
        Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
    };
    let (start, mut slowest, mut longest) = (Instant::now(), Duration::ZERO, Duration::ZERO);
    while !text(&h).ends_with("done") {
        assert!(start.elapsed().as_secs() < 100, "{}", text(&h));
        let mut p = h.poll();
        unsafe { libc::poll(p.as_mut_ptr(), 2, 1000) };
        let (t, c) = (Instant::now(), computed());
        h.ready();
        slowest = slowest.max(computed() - c);
        longest = longest.max(t.elapsed());
    }
    println!("in {:.1} s, the longest turn {slowest:?} of computing, {longest:?} in all, {} MB more", start.elapsed().as_secs_f32(), memory().saturating_sub(before));
    // a turn is 4 ms
    assert!(slowest < Duration::from_millis(60), "{slowest:?}");
    // and waits for nothing
    assert!(longest < Duration::from_secs(1), "{longest:?}");
    // 10000 lines of 40 cells are 10 MB; other tests run beside this one
    assert!(memory() < before + 150, "{} MB, {before} MB before", memory());
    h.scroll(f32::MAX);
    assert!(text(&h).starts_with("a line of a flood"));
}

#[test]
fn a_program_that_does_not_read_blocks_nobody() {
    let h = sh("stty raw -echo; echo ready; sleep 30");
    turn(&h, 10.0, |h| text(h).contains("ready"));
    let t = Instant::now();
    h.paste(&"x".repeat(900_000));
    assert!(t.elapsed().as_millis() < 500);
    // it waits for the program, not in circles: the device takes a little more at first
    let (start, mut woken) = (Instant::now(), 0);
    while start.elapsed().as_millis() < 400 {
        let mut p = h.poll();
        woken += unsafe { libc::poll(p.as_mut_ptr(), 2, 50) };
        h.ready();
    }
    assert!(woken < 20, "{woken}");
}

#[test]
fn a_terminal_that_goes_leaves_no_process_and_no_file() {
    // other tests have terminals of their own: this one's file is known by its number
    let h = sh("trap '' HUP TERM; echo up; while :; do sleep 1; done");
    turn(&h, 10.0, |h| text(h).contains("up"));
    let (child, fds) = (pid(&h), h.poll().map(|p| p.fd));
    assert!(child > 0 && fds.iter().all(|f| *f >= 0) && !open_files().is_empty());
    let same = |fd: i32| std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
    let (master, end) = (same(fds[0]), std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fds[1])).unwrap());
    assert!(end.contains(&format!("Pid:\t{child}\n")));
    drop(h);
    // closed at once; another test may have got the numbers meanwhile, but never this child
    let end = std::fs::read_to_string(format!("/proc/self/fdinfo/{}", fds[1])).unwrap_or_default();
    assert!(master.is_some() && !end.contains(&format!("Pid:\t{child}\n")));
    // it ignores what it is told politely
    wait("the shell is still there, or nobody collected it", || gone(child));
    // one that was killed from outside is collected by the next turn
    let h = sh("echo up; sleep 30");
    turn(&h, 10.0, |h| text(h).contains("up"));
    let child = pid(&h);
    unsafe { libc::kill(child, libc::SIGKILL) };
    turn(&h, 10.0, |h| h.ended().is_some());
    assert!(gone(child) && h.poll().iter().all(|p| p.fd < 0));
}

#[test]
fn a_users_shell_is_found() {
    assert!(shell().get_program().to_string_lossy().starts_with('/'));
    let envs: Vec<_> = shell().get_envs().map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned()))).collect();
    assert!(envs.contains(&("TERM".into(), Some(TERM.into()))) && envs.contains(&("LINES".into(), None)));
}

#[test]
fn our_entry_is_the_compiled_source_and_the_keys_are_as_it_says() {
    let dist = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dist");
    let read = |folder: &Path| {
        let o = Command::new("infocmp").args(["-1", "-x", "-A"]).arg(folder).arg(TERM).output().ok()?;
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        // its first line says from which file
        Some(String::from_utf8(o.stdout).unwrap().lines().skip(1).map(str::to_string).collect::<Vec<_>>())
    };
    let made = std::env::temp_dir().join(format!("mship-terminfo-{}", std::process::id()));
    std::fs::create_dir_all(&made).unwrap();
    let tic = Command::new("tic").arg("-x").arg("-o").arg(&made).arg(dist.join("terminfo/xterm-256color.ti")).status();
    let (ours, fresh) = (read(&dist.join("rootfs").join(TERMINFO.trim_start_matches('/'))), tic.is_ok().then(|| read(&made)).flatten());
    std::fs::remove_dir_all(&made).unwrap();
    let (Some(ours), Some(fresh)) = (ours, fresh) else { return eprintln!("no ncurses here: not compared") };
    assert_eq!(ours, fresh);
    // in the mode a full screen program asks for (smkx)
    let app = alacritty_terminal::term::TermMode::APP_CURSOR;
    let (none, shift) = (crate::input::Mods::default(), crate::input::Mods { shift: true, ..Default::default() });
    for (name, key, mods) in [
        ("kcuu1", Key::Up, none),
        ("kcub1", Key::Left, none),
        ("khome", Key::Home, none),
        ("kend", Key::End, none),
        ("kich1", Key::Insert, none),
        ("kdch1", Key::Delete, none),
        ("kpp", Key::PageUp, none),
        ("knp", Key::PageDown, none),
        ("kcbt", Key::Tab, shift),
        ("kbs", Key::Backspace, none),
        ("kf1", Key::F(1), none),
        ("kf5", Key::F(5), none),
        ("kf12", Key::F(12), none),
        ("kf13", Key::F(1), shift),
        ("kLFT", Key::Left, shift),
    ] {
        let b = String::from_utf8(keys::bytes(&Stroke::key(key, mods), app).unwrap()).unwrap();
        let want = format!("\t{name}={},", b.replace('\x1b', "\\E").replace('\x7f', "^?"));
        assert!(ours.contains(&want), "{want}");
    }
}
