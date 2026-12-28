# rustc ignores `-C target-feature=+crt-static` for a glibc target unless its description says it is respected.
# The description is part of a target's identity: the standard library and every crate need the same one.
python rust_static_glibc() {
    import glob, json
    for p in glob.glob(d.getVar('RUST_TARGETS_DIR') + '*-mship-*.json'):
        with open(p) as f:
            spec = json.load(f)
        spec['crt-static-respected'] = True
        with open(p, 'w') as f:
            json.dump(spec, f, indent=4)
}
python () {
    if bb.data.inherits_class('rust-target-config', d):
        d.appendVarFlag('do_rust_gen_targets', 'postfuncs', ' rust_static_glibc')
}
