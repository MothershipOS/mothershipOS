# libevent 2.1.13's `make all` links an in-tree test binary (test/regress, a noinst_PROGRAMS) that fails to
# link on this toolchain (regress_main references testcase tables not on its link line) — a stock libevent
# issue, not ours. We don't ship ptest (not in DISTRO_FEATURES) or any libevent test/sample binary, so don't
# build them and don't run the ptest tasks (which would try to install the test binary we skipped).
EXTRA_OEMAKE:append = " noinst_PROGRAMS="
do_configure_ptest_base[noexec] = "1"
do_compile_ptest_base[noexec] = "1"
do_install_ptest_base[noexec] = "1"
