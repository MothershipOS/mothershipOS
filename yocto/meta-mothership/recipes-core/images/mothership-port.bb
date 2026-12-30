SUMMARY = "The port partition: the phone's own files (rootfs/ of its port, firmware), laid over the system"
LICENSE = "CLOSED"
inherit deploy nopackages mothership-port
DEPENDS = "erofs-utils-native"
# programs the port's layer builds for its services
PORT_PACKAGES ?= ""
# the manifest of the root's firmware, in the port: {files: [{path, sha256, url or local} or {path, link}]}
PORT_FIRMWARE ?= ""
DEPENDS += "${PORT_PACKAGES}"
S = "${UNPACKDIR}"
B = "${WORKDIR}/build"

python () {
    port = d.getVar('PORT_DIR')
    if not port:
        raise bb.parse.SkipRecipe("MACHINE has no mothershipOS port")
    uris = ["file://%s;subdir=in" % port_file(d, 'rootfs')]
    if d.getVar('PORT_FIRMWARE'):
        for f in port_json(d, d.getVar('PORT_FIRMWARE'))['files']:
            name = f['path'].replace('/', '_')
            if 'link' in f:
                continue
            if 'url' in f:
                uris.append("%s;name=%s;subdir=fw;downloadfilename=%s-%s;unpack=0" % (f['url'], name, f['sha256'][:12], name))
                d.setVarFlag('SRC_URI', name + '.sha256sum', f['sha256'])
            else:
                uris.append("file://%s;subdir=fw;unpack=0" % port_file(d, f['local']))
    d.setVar('SRC_URI', ' '.join(uris))
    d.setVar('SYSTEM_STAMP', port_stamp(d, 'system'))
}

do_compile[cleandirs] = "${B}/root"
python do_compile() {
    import hashlib, json, re, shutil, subprocess, time
    b, u, port = d.getVar('B'), d.getVar('UNPACKDIR'), d.getVar('PORT_DIR')
    root = b + '/root'
    shutil.copytree(u + '/in' + port + '/rootfs', root, symlinks=True, dirs_exist_ok=True)
    if d.getVar('PORT_FIRMWARE'):
        for f in port_json(d, d.getVar('PORT_FIRMWARE'))['files']:
            name = f['path'].replace('/', '_')
            to = root + '/usr/' + f['path'].removeprefix('usr/')
            os.makedirs(os.path.dirname(to), exist_ok=True)
            if 'link' in f:
                os.symlink(f['link'], to)
                continue
            src = u + '/fw/%s-%s' % (f['sha256'][:12], name) if 'url' in f else u + '/fw' + port + '/' + f['local']
            with open(src, 'rb') as i:
                data = i.read()
            if hashlib.sha256(data).hexdigest() != f['sha256']:
                bb.fatal("%s: not the file the firmware manifest pins (SHA-256 differs)" % f['path'])
            with open(to, 'wb') as o:
                o.write(data)
    if (d.getVar('PORT_PACKAGES') or '').strip():
        shutil.copytree(d.getVar('STAGING_DIR_HOST') + '/usr/local/lib/mothership', root + '/usr/local/lib/mothership', dirs_exist_ok=True)
    # which sources this is, for the handle tests' results; when, for the clock of a phone that was never online
    os.makedirs(root + '/usr/share/mothership', exist_ok=True)
    with open(root + '/usr/share/mothership/build.json', 'w') as f:
        json.dump({'device': os.path.basename(port), 'system': d.getVar('SYSTEM_STAMP'), 'built': int(time.time())}, f)
    # its units: enabled by their [Install], as systemctl enable would
    units = root + '/etc/systemd/system'
    for n in sorted(os.listdir(units)) if os.path.isdir(units) else []:
        p = units + '/' + n
        if os.path.isfile(p):
            with open(p) as f:
                text = f.read()
            for k, v in re.findall(r'^(WantedBy|RequiredBy)=(.*)$', text, re.M):
                for t in v.split():
                    w = '%s/%s.%s' % (units, t, {'WantedBy': 'wants', 'RequiredBy': 'requires'}[k])
                    os.makedirs(w, exist_ok=True)
                    os.symlink('../' + n, w + '/' + n)
    for top, dirs, files in os.walk(root):
        for n in dirs + files:
            p = os.path.join(top, n)
            if not os.path.islink(p):
                os.chmod(p, 0o755 if os.path.isdir(p) or os.stat(p).st_mode & 0o100 else 0o644)
    os.chmod(root, 0o755)
    subprocess.check_call(['mkfs.erofs', '-zlz4hc', '-T0', '--all-root', '-Lmship-port', b + '/mothership-port-%s.erofs' % d.getVar('MACHINE'), root])
}
do_install[noexec] = "1"
do_deploy() {
	install -m 0644 ${B}/mothership-port-${MACHINE}.erofs ${DEPLOYDIR}/
	tar -C ${B}/root --owner=0 --group=0 -czf ${DEPLOYDIR}/mothership-port-${MACHINE}.tar.gz .
}
addtask deploy after do_compile before do_build
