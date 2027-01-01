# One perl binary with every core XS module linked in (no dynamic
# loading). It finds its library under the slot path. Configure records
# who, where and when it ran; those are fixed so the same plan gives the
# same product. patches/: the fix for CVE-2026-15534 (regex
# superlinear cache overflow), from perl 5.45.2; blead's libnet 3.16 and
# 3.17 (CVE-2026-93469, CVE-2026-40558); podlators' Pod::Text fix
# (CVE-2026-82560); YAML-Tiny 1.77's regex fix, as CPAN-Meta-YAML 0.021
# (CVE-2026-148636); File-Path 2.21's four fixes (CVE-2026-139841,
# 139842, 139843, 139845); Module-Load 0.40's two (CVE-2026-151128,
# 151129); JSON-PP 4.19's seven fixes (CVE-2026-118860..118864, 160812,
# 160813); Time-Local 1.37's fix (CVE-2026-162488); and libnet 3.18/3.19's
# five fixes (CVE-2026-140091, 160808..160810, 161207). No stable perl has them.
tar -xf "$SRC/$SOURCES"
cd perl-$VERSION
for p in "$FILES"/patches/*.patch; do
	patch -p1 -i "$p"
done
sh Configure -des -Dprefix="$LIVE" -Dcc=cc -Dld=cc -Dar=ar -Dnm=nm \
	-Doptimize=-O2 -Uusedl -Dusenm=false \
	-Dman1dir=none -Dman3dir=none \
	-Dcf_by=oath -Dcf_email=oath@oath -Dperladmin=oath@oath \
	-Dmyhostname=oath -Dmydomain=.oath -Dmyuname=oath -Dosvers=oath
# Configure always records the time it ran; set it in config.sh and
# regenerate what reads it (config.h, Config, perlbug).
t='Thu Jan  1 00:00:00 UTC 1970'
sed -i -e "s/^cf_time=.*/cf_time='$t'/" \
	-e "s/^# Configuration time: .*/# Configuration time: $t/" config.sh
sh Configure -S
make -j"$JOBS"
make install DESTDIR=/tmp/dest
# Config records the compiler's search paths (for building XS modules):
# name them by the compiler's slot, not its hash, so this product does
# not change with every pkg:gcc or pkg:glibc.
for f in "/tmp/dest$LIVE"/lib/*/*/Config.pm "/tmp/dest$LIVE"/lib/*/*/Config_heavy.pl; do
	sed -i -e 's|/oath/store/pkg/gcc/sha256-[0-9a-f]*/|/oath/store/pkg/gcc/live/|g' \
		-e 's|/oath/store/pkg/glibc/sha256-[0-9a-f]*/|/oath/store/pkg/glibc/live/|g' "$f"
done
cp -a "/tmp/dest$LIVE/bin" "/tmp/dest$LIVE/lib" /out/
