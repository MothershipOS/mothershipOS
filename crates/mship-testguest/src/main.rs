//! mship-testguest: init of the test VM (one static binary in an initramfs). It answers the handle tests' commands.
//!
//! As process 1 it mounts the kernel's filesystems, brings `lo` up and keeps one server process running: a command that
//! crashes takes the server down, not the VM. The host asks over vsock (port [`transport::PORT`]): vsock is no handle
//! class, so the answers arrive whatever class is broken. What happens at boot is also in the kernel log (hvc0, the
//! VM's kernel.log), for a guest that never answers.
//!
//! `mship-testguest <class>.<command> [json]` runs one command by hand; `mship-testguest serve <socket>` serves on a unix
//! socket (tests on a PC).

mod builtin;
mod classes;
mod init;
mod transport;

fn main() {
    if std::process::id() == 1 {
        init::run();
    }
    let a: Vec<String> = std::env::args().skip(1).collect();
    match a.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["serve", path] => {
            if let Err(e) = transport::serve_unix(path) {
                eprintln!("{path}: {e}");
                std::process::exit(1);
            }
        }
        [command, args @ ..] => {
            let args = args.first().and_then(|v| serde_json::from_str(v).ok()).unwrap_or_default();
            let r = transport::answer(command, &args);
            println!("{r}");
            std::process::exit(if r["ok"] == true { 0 } else { 1 });
        }
        [] => {
            eprintln!("usage: mship-testguest <class>.<command> [json arguments] | serve <socket>");
            std::process::exit(2);
        }
    }
}
