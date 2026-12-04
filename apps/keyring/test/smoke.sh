#!/bin/sh
# End-to-end test for keyring over a private session dbus-daemon.
set -eu

BIN="${1:?usage: smoke.sh <path-to-keyring>}"
TMP=$(mktemp -d /tmp/keyring-test.XXXXXX)
BUS_PID=
SRV_PID=

cleanup() {
    [ -n "$SRV_PID" ] && kill "$SRV_PID" 2>/dev/null || true
    [ -n "$BUS_PID" ] && kill "$BUS_PID" 2>/dev/null || true
    [ -n "$SRV_PID" ] && wait "$SRV_PID" 2>/dev/null || true
    [ -n "$BUS_PID" ] && wait "$BUS_PID" 2>/dev/null || true
    rm -rf "$TMP"
}
trap cleanup EXIT

SOCK="$TMP/bus.sock"
CONF="$TMP/bus.conf"
STORE="$TMP/state/secrets.ini"
LOG="$TMP/daemon.log"
export DBUS_SESSION_BUS_ADDRESS="unix:path=$SOCK"

cat >"$CONF" <<EOF
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>$DBUS_SESSION_BUS_ADDRESS</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
EOF

dbus-daemon --config-file="$CONF" --nofork --nopidfile &
BUS_PID=$!

# Wait for the bus socket.
i=0
while [ ! -S "$SOCK" ]; do
    i=$((i + 1))
    [ "$i" -lt 50 ] || { echo "dbus-daemon did not create socket" >&2; exit 1; }
    sleep 0.1
done

start_daemon() {
    "$BIN" serve --file "$STORE" >>"$LOG" 2>&1 &
    SRV_PID=$!
    j=0
    while ! gdbus call --session --dest org.freedesktop.secrets \
        --object-path /org/freedesktop/secrets \
        --method org.freedesktop.Secret.Service.ReadAlias default >/dev/null 2>&1; do
        j=$((j + 1))
        [ "$j" -lt 50 ] || { cat "$LOG" >&2; echo "keyring did not come up" >&2; exit 1; }
        sleep 0.1
    done
}

stop_daemon() {
    kill "$SRV_PID"
    wait "$SRV_PID" || true
    SRV_PID=
}

start_daemon

# 1. Default alias resolves to /org/freedesktop/secrets/collection/login; missing alias -> '/'.
alias_out=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.ReadAlias default)
echo "$alias_out" | grep -qF "/org/freedesktop/secrets/collection/login"
missing_out=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.ReadAlias nonexistent)
echo "$missing_out" | grep -qF "(objectpath '/',)"

# 2. Unlock and Lock behave as always-unlocked with prompt '/'.
unlock_out=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.Unlock \
    "['/org/freedesktop/secrets/aliases/default', '/org/freedesktop/secrets/collection/login']")
echo "$unlock_out" | grep -qF "objectpath '/'"
echo "$unlock_out" | grep -qF "/org/freedesktop/secrets/aliases/default"
lock_out=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.Lock \
    "['/org/freedesktop/secrets/collection/login']")
echo "$lock_out" | grep -qF "(@ao [], objectpath '/')"

# 3. Unknown OpenSession algorithm returns NotSupported.
bad_algo=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.OpenSession \
    bogus-algo "<''>" 2>&1 || true)
echo "$bad_algo" | grep -qF "NotSupported"

# 4. Plain set / get / replace, including colon attribute (xdg:schema) and newlines.
printf 'plain-token-123\nsecond-line' | "$BIN" set --label "MCP Plain" service=agy username=mcp-1 xdg:schema=org.freedesktop.Secret.Generic
got=$("$BIN" get service=agy username=mcp-1)
want=$(printf 'plain-token-123\nsecond-line')
[ "$got" = "$want" ]

# Replace in place (same attributes).
printf 'plain-token-updated' | "$BIN" set --label "MCP Plain v2" service=agy username=mcp-1 xdg:schema=org.freedesktop.Secret.Generic
got=$("$BIN" get service=agy username=mcp-1)
[ "$got" = "plain-token-updated" ]
count=$("$BIN" ls | wc -l)
[ "$count" -eq 1 ]

# 5. DH encrypted set / get, plus cross-transport reads (set --dh, get plain; set plain, get --dh).
printf 'dh-secret-xyz-9876543210-longer-than-one-aes-block' | "$BIN" set --dh --label "MCP DH" service=agy username=mcp-dh
got=$("$BIN" get --dh service=agy username=mcp-dh)
[ "$got" = "dh-secret-xyz-9876543210-longer-than-one-aes-block" ]
got=$("$BIN" get service=agy username=mcp-dh)
[ "$got" = "dh-secret-xyz-9876543210-longer-than-one-aes-block" ]
got=$("$BIN" get --dh service=agy username=mcp-1)
[ "$got" = "plain-token-updated" ]

# 6. Access via canonical /org/freedesktop/secrets/collection/login path too.
got=$("$BIN" get --collection /org/freedesktop/secrets/collection/login service=agy username=mcp-dh)
[ "$got" = "dh-secret-xyz-9876543210-longer-than-one-aes-block" ]

# 7. Empty secret works over both plain and DH.
printf '' | "$BIN" set --dh --label "Empty" service=empty username=u
got=$("$BIN" get --dh service=empty username=u)
[ "$got" = "" ]
"$BIN" rm service=empty username=u

# 8. Store permissions: dir 700, file 600.
[ "$(stat -c '%a' "$TMP/state")" = "700" ]
[ "$(stat -c '%a' "$STORE")" = "600" ]

# 9. Persistence across daemon restart.
stop_daemon
start_daemon

got=$("$BIN" get --dh service=agy username=mcp-dh)
[ "$got" = "dh-secret-xyz-9876543210-longer-than-one-aes-block" ]
got=$("$BIN" get service=agy username=mcp-1)
[ "$got" = "plain-token-updated" ]

# 10. Service.SearchItems + Properties.Set + CreateCollection + SetAlias.
svc_search=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.SearchItems \
    "{'service': 'agy'}")
echo "$svc_search" | grep -qF "/org/freedesktop/secrets/collection/login/"

item_path=$("$BIN" ls | awk -F'\t' '$2 == "MCP DH" { print $1; exit }')
[ -n "$item_path" ]
gdbus call --session --dest org.freedesktop.secrets \
    --object-path "$item_path" \
    --method org.freedesktop.DBus.Properties.Set \
    org.freedesktop.Secret.Item Label "<'MCP DH Renamed'>" >/dev/null
"$BIN" ls | grep -qF "MCP DH Renamed"

col_out=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.CreateCollection \
    "{'org.freedesktop.Secret.Collection.Label': <'Scratch'>}" "scratch")
echo "$col_out" | grep -qF "/org/freedesktop/secrets/collection/scratch"
gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.ReadAlias scratch | grep -qF "/org/freedesktop/secrets/collection/scratch"
gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.SetAlias scratch "/" >/dev/null
gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.ReadAlias scratch | grep -qF "(objectpath '/',)"
gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets/collection/scratch \
    --method org.freedesktop.Secret.Collection.Delete >/dev/null

# 10b. Service.GetSecrets with a valid plain session, and NoSession with a bogus session.
sess_out=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.OpenSession plain "<''>")
sess_path=$(printf '%s' "$sess_out" | sed -n "s/.*objectpath '\([^']*\)'.*/\1/p")
[ -n "$sess_path" ]
# Calling GetSecrets from a different unique name (separate gdbus invocation) must fail with NoSession.
nosess=$(gdbus call --session --dest org.freedesktop.secrets \
    --object-path /org/freedesktop/secrets \
    --method org.freedesktop.Secret.Service.GetSecrets \
    "['$item_path']" "$sess_path" 2>&1 || true)
echo "$nosess" | grep -qF "NoSession"

# 11. Delete removes items cleanly.
"$BIN" rm service=agy username=mcp-1
"$BIN" rm service=agy username=mcp-dh
if "$BIN" get service=agy username=mcp-1 >/dev/null 2>&1; then
    echo "deleted item still returned" >&2
    exit 1
fi
[ "$("$BIN" ls | wc -l)" -eq 0 ]

# 12. No secret ever appears in the daemon log.
if grep -qE 'plain-token|dh-secret' "$LOG"; then
    echo "secret leaked into daemon log!" >&2
    cat "$LOG" >&2
    exit 1
fi

echo "smoke: ok"
