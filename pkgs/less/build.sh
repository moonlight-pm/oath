# less, the pager. patches/: upstream fixes no release has yet,
# CVE-2026-145754 (an escape sequence nested in an OSC 8 URI got past -R) and
# CVE-2026-158802 (an oversized OSC type number wrapped pansi->otype past -R).
tar -xf "$SRC/$SOURCES"
cd "less-$VERSION"
for p in "$FILES"/patches/*.patch; do
	patch -p1 -i "$p"
done
./configure --prefix="$LIVE" --sysconfdir=/etc --with-regex=posix
make -j"$JOBS"
make install DESTDIR=/tmp/dest
cp -a "/tmp/dest$LIVE/bin" /out/
