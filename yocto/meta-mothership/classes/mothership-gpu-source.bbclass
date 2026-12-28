# A project of host/gpu/source.json: its pinned revision and our patches (host/gpu/patches/<project>)
GPU_PROJECT ?= "${BPN}"
python () {
    import glob, json
    base = d.getVar('MOTHERSHIP_DIR') + '/host/gpu'
    bb.parse.mark_dependency(d, base + '/source.json')
    name = d.getVar('GPU_PROJECT')
    bb.parse.mark_dependency(d, base + '/patches/' + name)
    with open(base + '/source.json') as f:
        s = json.load(f)[name]
    proto, rest = s['git'].split('://', 1)
    d.setVar('SRC_URI', "git://%s;protocol=%s;nobranch=1;name=main " % (rest, proto) + ' '.join('file://' + p for p in sorted(glob.glob('%s/patches/%s/*.patch' % (base, name)))) + ' ' + (d.getVar('SRC_URI') or ''))
    d.setVar('SRCREV_main', s['rev'])
}
SRCREV_FORMAT = "main"
# where the VMM's own libraries live, away from the system's
GPU_PREFIX = "/opt/mship-gpu"
SYSROOT_DIRS += "${GPU_PREFIX}"
