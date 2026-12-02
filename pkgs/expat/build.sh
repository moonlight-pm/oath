# libexpat, shared, with headers and pkg-config; no xmlwf. patches/, in order:
# Oath backports of upstream's open pull requests #1535 (CVE-2026-141595, the
# per-tag scan over #IMPLIED attributes) and #1545 (CVE-2026-141596, suspension
# inside an entity's CDATA section), then upstream's merged fix for 2.12.0,
# which no release has yet: CVE-2026-137992 (repeated ATTLIST declarations of
# one attribute cost quadratic CPU).
tar -xf "$SRC/$SOURCES"
cd "expat-$VERSION"
for p in "$FILES"/patches/*.patch; do
	patch -p1 -i "$p"
done
./configure --prefix="$LIVE" --libdir="$LIVE/$LIBDIR" --disable-static --without-xmlwf --without-examples \
	--without-tests --without-docbook
make -j"$JOBS"
make install DESTDIR=/tmp/dest
cp -a "/tmp/dest$LIVE/include" "/tmp/dest$LIVE/$LIBDIR" /out/
rm -rf "/out/$LIBDIR/cmake" "/out/$LIBDIR"/*.la
