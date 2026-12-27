# CPython, with its stdlib extensions as shared modules (lib-dynload):
# ssl and hashlib against pkg:openssl (which trusts curl's CA bundle),
# ctypes against pkg:libffi, pyexpat against pkg:expat. Not built: those
# whose libraries Oath does not have (SQLite, Tk). It finds its stdlib by
# its own path. patches/: upstream's 3.15 fix for CVE-2026-147483 (gh-163335).
tar -xf "$SRC/$SOURCES"
cd "Python-$VERSION"
for p in "$FILES"/patches/*.patch; do
	patch -p1 -i "$p"
done
./configure --prefix=/ --without-ensurepip --disable-test-modules --with-system-expat
make -j"$JOBS"
make install DESTDIR=/out
# CPython compiles with -g, and its DWARF names the compiler's store
# path: drop it, or every file changes with every pkg:gcc.
strip --strip-debug "/out/bin/python$(echo "$VERSION" | cut -d. -f1,2)"
find /out/lib -name '*.so' -exec strip --strip-debug {} +
rm -rf /out/share /out/lib/libpython*.a /out/lib/python3*/config-*/libpython*.a \
	/out/lib/python3*/idlelib /out/lib/python3*/tkinter \
	/out/lib/python3*/turtledemo /out/bin/idle3*
