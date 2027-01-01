# For a Cargo recipe with skia-safe: Skia and its bindings come from the recipe skia-binaries, nothing is downloaded and
# nothing of Skia is compiled here. The features in the crates' Cargo.toml may not ask for more than that recipe builds.
inherit cargo_common
# :append, as a recipe may set DEPENDS after the inherit line
DEPENDS:append = " skia-binaries freetype fontconfig libpng zlib expat"
SKIA_BINARIES = "${STAGING_DATADIR}/skia-binaries/skia-binaries.tar.gz"
export SKIA_BINARIES_URL = "file://${SKIA_BINARIES}"
RUSTFLAGS:append = " -C link-arg=-lpng16 -C link-arg=-lz -C link-arg=-lexpat"

python () {
    import glob, os, tomllib
    # another version of the crate would want another Skia and other bindings
    recipes = glob.glob(d.getVar('MOTHERSHIP_DIR') + '/yocto/meta-mothership/recipes-*/*/skia-binaries_*.bb')
    have = os.path.basename(recipes[0])[len('skia-binaries_'):-len('.bb')]
    lock = d.getVar('CRATES_LOCK')
    bb.parse.mark_dependency(d, lock)
    with open(lock, 'rb') as f:
        for c in tomllib.load(f)['package']:
            if c['name'] in ('skia-safe', 'skia-bindings') and c['version'] != have:
                bb.fatal("%s has %s %s, the recipe skia-binaries %s (docs/skia.md)" % (lock, c['name'], c['version'], have))
}

# without the archive the crate's build script would try to fetch Skia itself
do_compile:prepend() {
	[ -f "${SKIA_BINARIES}" ] || bbfatal "no ${SKIA_BINARIES} (recipe skia-binaries)"
}
