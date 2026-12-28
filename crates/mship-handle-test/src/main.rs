//! mship-handle-test: does the phone's hardware reach a VM? (`--help`; the runner: mship_handle_test::runner)

use mship_handle_test::runner;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(match a.first().map(String::as_str) {
        Some("--case") => runner::case_main(&a[1..]),
        Some("--guard") => runner::guard_main(),
        Some("-h" | "--help") => {
            println!("{}", runner::USAGE);
            0
        }
        _ => runner::main(&a),
    });
}
