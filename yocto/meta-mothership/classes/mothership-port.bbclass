# A recipe that reads the phone's port (PORT_DIR, set by the port's layer for its machine): port.json and what it names.
PACKAGE_ARCH = "${MACHINE_ARCH}"

def port_file(d, rel):
    """A file of the port's repository; the recipe is parsed again when it changes"""
    p = os.path.join(d.getVar('PORT_DIR') or '/nonexistent', rel)
    bb.parse.mark_dependency(d, p)
    return p

def port_read(d, rel):
    p = port_file(d, rel)
    if not os.path.exists(p):
        raise bb.parse.SkipRecipe("%s: not a mothershipOS port (no %s)" % (d.getVar('PORT_DIR'), rel))
    with open(p) as f:
        return f.read()

def port_json(d, rel='port.json'):
    import json
    return json.loads(port_read(d, rel))

def port_stamp(d, part):
    """What this tree builds (mothership.handles.stamp): boot or system"""
    H = mothership.handles
    top, device = d.getVar('MOTHERSHIP_DIR'), os.path.basename(d.getVar('PORT_DIR'))
    files = H.boot_inputs(top, device) if part == 'boot' else H.inputs(top, device, H.SYSTEM)
    # the folders too: a new file (a patch) changes the stamp and no file the last parse knew
    for f in files + sorted({os.path.dirname(f) for f in files}):
        bb.parse.mark_dependency(d, os.path.normpath(top + '/' + f))
    return H.stamp(top, device)[part]

def port_get(d, path):
    v = port_json(d)
    for k in path.split('/'):
        if k not in v:
            bb.fatal("%s/port.json: no %s" % (d.getVar('PORT_DIR'), path))
        v = v[k]
    return str(v)
