# keyring: Freedesktop Secret Service (org.freedesktop.secrets) daemon and CLI.
cp -a "$SRC/keyring" /tmp/keyring
cd /tmp/keyring
make -j"$JOBS" PREFIX="$LIVE"
sh test/smoke.sh build/keyring
make install PREFIX="$LIVE" DESTDIR=/tmp/dest
cp -a "/tmp/dest$LIVE/bin" /out/
/out/bin/keyring --version | grep -qF "keyring "
