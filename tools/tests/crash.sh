#!/bin/sh
# crash.sh -- the crash reporter: a native extension that crashes the interpreter
# must produce a dump and upload it to the (mock) crash API, and every opt-out /
# failure path must leave the interpreter behaving exactly as it did before.
#
#   sh tools/tests/crash.sh bin/cob_interp bin/popcorn_comp <cc>
#
# Needs: cob_crash next to the interpreter, python3 (mock server), a C compiler,
# curl. Skips (exit 0) on Windows shells and when a tool is missing.
INTERP=$1
CC_BIN=$3
cd "$(dirname "$0")/../.." || exit 1
ROOT=$(pwd)
case "$INTERP" in /*) ;; *) INTERP="$ROOT/$INTERP" ;; esac
BIN=$(dirname "$INTERP")
REPORTER="$BIN/cob_crash"

case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) echo "skip: Unix-only test"; exit 0 ;; esac
[ -x "$REPORTER" ] || { echo "FAIL: $REPORTER missing (make cob_crash)"; exit 1; }
for need in python3 curl; do command -v $need >/dev/null 2>&1 || { echo "skip: $need not found"; exit 0; }; done
[ -n "$CC_BIN" ] || for c in gcc cc clang; do command -v $c >/dev/null 2>&1 && { CC_BIN=$c; break; }; done
[ -n "$CC_BIN" ] || { echo "skip: no C compiler"; exit 0; }

T=$(mktemp -d)
SERVER_PID=""
cleanup() { [ -n "$SERVER_PID" ] && kill "$SERVER_PID" 2>/dev/null; rm -rf "$T"; }
trap cleanup EXIT
fails=0
check() { if [ "$2" = ok ]; then echo "ok    $1"; else echo "FAIL  $1  ($2)"; fails=$((fails + 1)); fi; }

# ---- the crashing program: a C extension that dereferences NULL / aborts
mkdir -p "$T/p" "$T/api" "$T/dumps"
cat > "$T/p/boom.c" <<'EOC'
#include <stdlib.h>
#include "cob.h"
COB_EXPORT CobValue boom(CobValue *argv, int argc)  { volatile int *p = 0; *p = 1; return cob_int(0); }
COB_EXPORT CobValue stop(CobValue *argv, int argc)  { abort(); return cob_int(0); }
EOC
if [ "$(uname -s)" = Darwin ]; then
    $CC_BIN -dynamiclib -I"$ROOT/include" -o "$T/p/boom.so" "$T/p/boom.c" || exit 1
else
    $CC_BIN -shared -fPIC -I"$ROOT/include" -o "$T/p/boom.so" "$T/p/boom.c" || exit 1
fi
printf 'extern boom() from "boom.so"\npop("before")\nboom()\npop("after")\n' > "$T/p/segv.cob"
printf 'extern stop() from "boom.so"\npop("before")\nstop()\npop("after")\n' > "$T/p/abort.cob"

# ---- the mock API
python3 "$ROOT/tools/tests/crash_server.py" "$T/api" > /dev/null 2>&1 < /dev/null &
SERVER_PID=$!
i=0; while [ ! -f "$T/api/port" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
[ -f "$T/api/port" ] || { echo "FAIL  mock server did not start"; exit 1; }
URL="http://127.0.0.1:$(cat "$T/api/port")/v1/crashs"

run() {  # run <env...> -- <program>; stdout -> $T/out, stderr -> $T/err; status in $RC
    prog=$1; shift
    ( cd "$T/p" && env "$@" COB_CRASH_DIR="$T/dumps" COB_CRASH_URL="$URL" setsid "$INTERP" "$prog" --no-cache > "$T/out" 2> "$T/err" < /dev/null )
    RC=$?
}
nreq() { ls "$T/api"/req.[0-9]* 2>/dev/null | grep -vc '\.hdr$'; }

# 1. segfault with reporting on: dies by SIGSEGV as before, dump is uploaded, then deleted
run segv.cob COB_CRASH_REPORTS=on
[ $RC -eq 139 ] && check "segv: still dies by SIGSEGV (status 139)" ok || check "segv: still dies by SIGSEGV" "status $RC"
cp "$T/out" "$T/out_on"
[ "$(nreq)" = 1 ] && check "segv: exactly one upload" ok || check "segv: uploads" "$(nreq)"
if [ -f "$T/api/req.1" ]; then
    grep -qa 'name="dump"' "$T/api/req.1" && grep -qa 'MDMP' "$T/api/req.1" && check "upload carries an MDMP dump" ok || check "upload carries an MDMP dump" "no dump part"
    grep -qa -A2 'name="kind"' "$T/api/req.1" && grep -qa '^signal' "$T/api/req.1" && check "upload says kind=signal" ok || check "kind" "missing"
    head -1 "$T/api/req.1.hdr" | grep -q '^/v1/crashs' && check "POST goes to /v1/crashs" ok || check "path" "$(head -1 "$T/api/req.1.hdr")"
    grep -qi '^User-Agent: cob_crash/' "$T/api/req.1.hdr" && check "User-Agent is cob_crash/<version>" ok || check "user agent" "missing"
fi
[ -z "$(ls "$T/dumps")" ] && check "segv: dump deleted after a 2xx answer" ok || check "segv: dump left behind" "$(ls "$T/dumps")"

# 2. abort() (SIGABRT) goes through the same path
run abort.cob COB_CRASH_REPORTS=on
[ $RC -eq 134 ] && check "abort: still dies by SIGABRT (status 134)" ok || check "abort: status" "$RC"
[ "$(nreq)" = 2 ] && check "abort: uploaded" ok || check "abort: uploads" "$(nreq)"

# 3. COB_CRASH_REPORTS=off: nothing hooked, nothing written, nothing sent
before=$(nreq)
run segv.cob COB_CRASH_REPORTS=off
[ $RC -eq 139 ] && [ "$(nreq)" = "$before" ] && [ -z "$(ls "$T/dumps")" ] && check "off: no dump, no upload, same death" ok || check "off" "rc=$RC uploads=$(nreq) dumps=$(ls "$T/dumps")"
cmp -s "$T/out" "$T/out_on" && check "stdout is identical with the hook on and off" ok || check "stdout differs" "on=$(cat "$T/out_on") off=$(cat "$T/out")"

# 4. no cob_crash beside the interpreter: the hook is not installed at all
mkdir -p "$T/alone/lib"; cp "$INTERP" "$T/alone/cob_interp"; cp "$BIN"/lib/* "$T/alone/lib/" 2>/dev/null
( cd "$T/p" && COB_CRASH_REPORTS=on COB_CRASH_DIR="$T/dumps" COB_CRASH_URL="$URL" "$T/alone/cob_interp" segv.cob --no-cache > "$T/out" 2> "$T/err" < /dev/null )
[ $? -eq 139 ] && [ "$(nreq)" = "$before" ] && check "no cob_crash next to the exe: behaves as before" ok || check "no reporter" "rc=$? uploads=$(nreq)"

# 5. ask (the default) without a terminal: dump kept, nothing sent, one stderr line
run segv.cob COB_CRASH_REPORTS=ask
n=$(ls "$T/dumps"/*.dmp 2>/dev/null | wc -l)
[ "$n" = 1 ] && [ "$(nreq)" = "$before" ] && grep -q 'not sent' "$T/err" && check "ask without a tty: kept, not sent" ok || check "ask" "dumps=$n uploads=$(nreq) err=$(cat "$T/err")"

# 6. --upload-pending sends it once reporting is on
COB_CRASH_REPORTS=on COB_CRASH_DIR="$T/dumps" COB_CRASH_URL="$URL" "$REPORTER" --upload-pending > /dev/null 2>&1
[ "$(nreq)" = $((before + 1)) ] && [ -z "$(ls "$T/dumps")" ] && check "--upload-pending sends and clears the kept dump" ok || check "--upload-pending" "uploads=$(nreq) dumps=$(ls "$T/dumps")"

# 7. the server errors: the dump is kept with its attempt counted; a later retry sends it
touch "$T/api/fail"; before=$(nreq)
run segv.cob COB_CRASH_REPORTS=on
d=$(ls "$T/dumps"/*.dmp 2>/dev/null | head -1)
[ -n "$d" ] && grep -q '^attempts=1' "${d%.dmp}.meta" && check "server 500: dump kept, attempt counted" ok || check "server 500" "dump=$d"
rm -f "$T/api/fail"
COB_CRASH_REPORTS=on COB_CRASH_DIR="$T/dumps" COB_CRASH_URL="$URL" "$REPORTER" --upload-pending > /dev/null 2>&1
[ -z "$(ls "$T/dumps")" ] && check "retry after the outage sends it" ok || check "retry" "$(ls "$T/dumps")"

# 8. never over plain http to a remote host
COB_CRASH_REPORTS=on COB_CRASH_DIR="$T/dumps" COB_CRASH_URL="http://example.com/v1/crashs" "$REPORTER" --report --kind panic --pid $$ > /dev/null 2> "$T/err"
grep -q 'not an https URL' "$T/err" && [ -n "$(ls "$T/dumps"/*.dmp 2>/dev/null)" ] && check "remote http:// is refused, dump kept" ok || check "http refused" "$(cat "$T/err")"
rm -f "$T/dumps"/*

# 9. a panic report for a live process (what the panic hook does), with a note on stdin
sleep 30 & SLEEPER=$!
before=$(nreq)
printf 'panic at x.rs:1: boom\n\nbacktrace here\n' | COB_CRASH_REPORTS=on COB_CRASH_DIR="$T/dumps" COB_CRASH_URL="$URL" "$REPORTER" --report --kind panic --note-stdin --pid $SLEEPER > /dev/null 2>&1
kill $SLEEPER 2>/dev/null
last="$T/api/req.$(nreq)"
[ "$(nreq)" = $((before + 1)) ] && grep -qa 'panic at x.rs:1: boom' "$last" && grep -qa '^panic' "$last" && check "panic report: kind and note uploaded" ok || check "panic report" "uploads=$(nreq)"

echo ""
[ $fails -eq 0 ]
