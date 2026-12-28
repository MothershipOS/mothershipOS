# The crates of a Cargo.lock as SRC_URI, read when the recipe is parsed: the lock file is the only list.
# CRATES_LOCK: the lock file. Crates that aren't from crates.io are an error, except those of the workspace itself.
python () {
    import tomllib
    lock = d.getVar('CRATES_LOCK')
    bb.parse.mark_dependency(d, lock)
    with open(lock, 'rb') as f:
        packages = tomllib.load(f)['package']
    uris = []
    for c in packages:
        if 'source' not in c:
            continue
        if 'crates.io-index' not in c['source']:
            bb.fatal("%s: %s comes from %s, not crates.io" % (lock, c['name'], c['source']))
        uris.append("crate://crates.io/%s/%s" % (c['name'], c['version']))
        d.setVarFlag('SRC_URI', '%s-%s.sha256sum' % (c['name'], c['version']), c['checksum'])
    d.appendVar('SRC_URI', ' ' + ' '.join(uris))
}
