# libcups and its headers. The user and group are named so configure
# does not read the sandbox's /etc/passwd. 2.4.21 builds without DNS-SD
# as it is, so Oath carries no patch.
tar -xf "$SRC/$SOURCES"
cd "cups-$VERSION"
./configure --prefix="$LIVE" --sysconfdir=/etc --localstatedir=/var --with-rundir=/run/cups \
	--with-components=libcups --with-tls=no --disable-dbus --with-dnssd=no --disable-pam \
	--disable-libusb --disable-acl --with-ondemand=no \
	--with-cups-user=lp --with-cups-group=lp --with-system-groups=wheel
make -j"$JOBS"
make install DESTDIR=/tmp/dest
cp -a "/tmp/dest$LIVE/include" "/tmp/dest$LIVE/lib" /out/
rm -f /out/lib/*.a
