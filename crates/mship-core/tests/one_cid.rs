//! A VM's CID is what it got at its start (mship_core::vmnet). A program that reads vm.json's "cid" itself takes one VM for
//! another when two wish for the same, and knows nothing of a VM whose package has none.

use std::path::{Path, PathBuf};

/// vmnet itself, and the arguments of the test guest's commands (not vm.json)
const OTHERS: &[&str] = &["crates/mship-core/src/vmnet.rs", "crates/mship-testguest/src/classes/wifi.rs", "crates/mship-handle-test/src/classes/wifi.rs"];

fn files(d: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
        let (p, t) = (e.path(), e.file_type().unwrap());
        if t.is_dir() { files(&p, out) } else if t.is_file() { out.push(p) }
    }
}

/// The program without its tests: comments and the `mod tests` at its end may name a cid (`tests.rs` files too, below).
fn program(text: &str) -> String {
    let end = ["#[cfg(test)]\nmod tests {", "#[cfg(test)]\npub mod tests {"].iter().filter_map(|t| text.find(t)).min();
    let code = &text[..end.unwrap_or(text.len())];
    code.lines().filter(|l| !l.trim_start().starts_with("//") && !l.trim_start().starts_with('#')).collect::<Vec<_>>().join("\n")
}

/// The key as a program in any language here names it (serde_json, Python, jq), and a VM's address or card written out.
fn takes_a_cid(code: &str) -> Option<&'static str> {
    [r#""cid""#, "'cid'", "vm.json .cid", "jq .cid", "jq -r .cid"].into_iter().find(|k| code.contains(k)).or_else(|| {
        let digit_after = |k: &str| code.match_indices(k).any(|(i, _)| code[i + k.len()..].starts_with(|c: char| c.is_ascii_digit()));
        ["vsock:", "cid=", "10.200."].into_iter().find(|k| digit_after(k))
    })
}

#[test]
fn only_vmnet_reads_a_cid_from_vm_json() {
    let top = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut all = vec![];
    for c in std::fs::read_dir(top.join("crates")).unwrap().flatten() {
        files(&c.path().join("src"), &mut all);
    }
    assert!(all.len() > 50);
    // the scripts, units and settings on the phone
    files(&top.join("dist/rootfs"), &mut all);
    for d in std::fs::read_dir(top.join("devices")).into_iter().flatten().flatten() {
        files(&d.path().join("rootfs"), &mut all);
    }
    for p in all {
        let name = p.strip_prefix(&top).unwrap().to_string_lossy().into_owned();
        let Ok(text) = std::fs::read_to_string(&p) else { continue };
        if !OTHERS.contains(&name.as_str())
            && !name.ends_with("/tests.rs")
            && let Some(k) = takes_a_cid(&program(&text))
        {
            panic!("{name}: {k}: use mship_core::vmnet::cid (the number a running VM has)");
        }
    }
}

#[test]
fn it_finds_them() {
    for bad in [r#"v["cid"].as_u64()"#, r#"#[serde(rename = "x")] m.get("cid")"#, "jq -r .cid vm.json", "conf['cid']", r#"connect("vsock:3:5555")"#] {
        assert!(takes_a_cid(bad).is_some(), "{bad}");
    }
    for good in [r#"json!({"vsock": 1})"#, r#"format!("cid={}", cid(vm)?)"#, r#"format!("10.200.{cid}.1")"#] {
        assert!(takes_a_cid(good).is_none(), "{good}");
    }
    assert!(takes_a_cid(&program("fn a() {}\n#[cfg(test)]\nmod tests { json!({\"cid\": 3}) }")).is_none());
}
