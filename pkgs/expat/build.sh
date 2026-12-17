# libexpat, shared, with headers and pkg-config; no xmlwf. patches/, in
# upstream's merge order: upstream's fixes for 2.12.0, which no release has yet,
# CVE-2026-137992 (repeated ATTLIST declarations of one attribute cost quadratic
# CPU), CVE-2026-141595 (the per-tag scan over #IMPLIED attributes),
# CVE-2026-141596 (suspension inside an entity's CDATA section) and
# CVE-2026-154165 (a subparser underflowing the shared DTD's scaffold).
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
