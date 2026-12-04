# keyring: Freedesktop Secret Service (org.freedesktop.secrets) daemon and CLI.
cp -a "$SRC/keyring" /tmp/keyring
cd /tmp/keyring
make -j"$JOBS" PREFIX="$LIVE"
# The build sandbox has no /etc/passwd; dbus-daemon looks up the bus UID.
mkdir -p /etc
[ -e /etc/passwd ] || printf 'root:x:%s:%s::/tmp:/bin/sh\n' "$(id -u)" "$(id -g)" >/etc/passwd
[ -e /etc/group ] || printf 'root:x:%s:\n' "$(id -g)" >/etc/group
sh test/smoke.sh build/keyring
make install PREFIX="$LIVE" DESTDIR=/tmp/dest
cp -a "/tmp/dest$LIVE/bin" /out/
/out/bin/keyring --version | grep -qF "keyring "
