#!/usr/bin/env bash
# test-sign.sh - self-test for tools/sign-apk.sh (DS3.1: never sign with a wrong key).
#
# Usage: bash tools/test-sign.sh
# Prints PASS/FAIL per case; exits non-zero if any case fails.
# Runs a copy of sign-apk.sh with a temp HOME and stub zipalign, apksigner and keytool in a
# fake ANDROID_HOME / JAVA_HOME. Never reads or writes ~/.greenline-keys or the real pin file.

set -u
ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
SIGN="$ROOT/tools/sign-apk.sh"
T=$(mktemp -d) || exit 2
trap 'rm -rf "$T"' EXIT

NP=0
NF=0
pass() { echo "PASS $1"; NP=$((NP + 1)); }
fail() { echo "FAIL $1"; NF=$((NF + 1)); }

if [ ! -f "$SIGN" ]; then
    echo "FAIL sign-apk.sh not found: $SIGN"
    echo "test-sign: FAIL"
    exit 1
fi

# The copy reads its pin from its own folder: $T/tools/release-cert.sha256.
mkdir -p "$T/tools"
cp "$SIGN" "$T/tools/sign-apk.sh"
PIN_A=$(printf 'a%.0s' $(seq 64))
PIN_B=$(printf 'b%.0s' $(seq 64))

# ---- stubs -------------------------------------------------------------------------------
SDK="$T/sdk"
BT="$SDK/build-tools/35.0.0"
JDK="$T/jdk"
mkdir -p "$BT" "$JDK/bin"

cat >"$BT/zipalign" <<'SH'
#!/bin/bash
# no args: usage with the -P flag; -c: check passes; else copy <in> to <out>.
if [ $# -eq 0 ]; then echo "Usage: zipalign [-f] [-p] [-P <pagesize_kb>] [-v] [-z] <align> infile.zip outfile.zip" >&2; exit 2; fi
[ "$1" = "-c" ] && exit 0
n=$#; in="${@:n-1:1}"; out="${@:n:1}"
cp "$in" "$out"
SH

cat >"$BT/apksigner" <<'SH'
#!/bin/bash
# sign ... --out <out> <in>: copy; verify --print-certs: print STUB_DIGEST; other verify: OK.
if [ "$1" = "sign" ]; then
    out=""; prev=""
    for a in "$@"; do [ "$prev" = "--out" ] && out="$a"; prev="$a"; done
    cp "${@: -1}" "$out"; exit 0
fi
for a in "$@"; do
    if [ "$a" = "--print-certs" ]; then
        echo "Signer #1 certificate DN: CN=Greenline"
        echo "Signer #1 certificate SHA-256 digest: $STUB_DIGEST"
        echo "Signer #1 certificate SHA-1 digest: 0000000000000000000000000000000000000000"
        exit 0
    fi
done
[ "$2" = "--verbose" ] && echo "Verifies"
exit 0
SH

cat >"$JDK/bin/keytool" <<'SH'
#!/bin/bash
# -genkeypair: create the -keystore file, or fail when STUB_KEYTOOL_FAIL=1.
[ "${STUB_KEYTOOL_FAIL:-0}" = "1" ] && { echo "keytool error: stub failure" >&2; exit 1; }
ks=""; prev=""
for a in "$@"; do [ "$prev" = "-keystore" ] && ks="$a"; prev="$a"; done
[ -n "$ks" ] && echo "stub keystore" >"$ks"
exit 0
SH
chmod +x "$BT/zipalign" "$BT/apksigner" "$JDK/bin/keytool"

echo "unsigned apk" >"$T/in.apk"

# home_with_key <dir>: a HOME holding a keystore and its properties file
home_with_key() {
    mkdir -p "$1/.greenline-keys"
    echo "stub keystore" >"$1/.greenline-keys/greenline-release.jks"
    printf 'storePassword=%s\nkeyPassword=%s\n' stubpass stubpass >"$1/.greenline-keys/keystore.properties"
}

# run <home> <digest> <out> [VAR=value...]: runs the copy, sets OUT/RC
OUT=""
RC=0
run() {
    local home=$1 digest=$2 out=$3
    shift 3
    OUT=$(env HOME="$home" ANDROID_HOME="$SDK" JAVA_HOME="$JDK" STUB_DIGEST="$digest" "$@" \
        bash "$T/tools/sign-apk.sh" "$T/in.apk" "$out" 2>&1)
    RC=$?
}

printf '%s\n' "$PIN_A" >"$T/tools/release-cert.sha256"

# ---- case 1: empty HOME, no keystore -> stop, say restore, make no key folder ---------------
H="$T/home1"; mkdir -p "$H"
run "$H" "$PIN_A" "$T/out1.apk"
if [ $RC -ne 0 ] && grep -qi "restore" <<<"$OUT" && [ ! -e "$H/.greenline-keys" ] && [ ! -e "$T/out1.apk" ]; then
    pass "1 empty HOME: stops, says restore, no .greenline-keys"
else
    fail "1 empty HOME: rc $RC, .greenline-keys $( [ -e "$H/.greenline-keys" ] && echo made || echo absent): $OUT"
fi

# ---- case 2: signer digest differs from the pin -> stop, no output file ---------------------
H="$T/home2"; home_with_key "$H"
run "$H" "$PIN_B" "$T/out2.apk"
if [ $RC -ne 0 ] && [ ! -e "$T/out2.apk" ] && grep -qF "is not the released one" <<<"$OUT"; then
    pass "2 other signer digest: stops, says not the released one, no output file"
else
    fail "2 other signer digest: rc $RC, output $( [ -e "$T/out2.apk" ] && echo written || echo absent): $OUT"
fi

# ---- case 3: matching digest -> OK, output file present ------------------------------------
H="$T/home3"; home_with_key "$H"
run "$H" "$PIN_A" "$T/out3.apk"
if [ $RC -eq 0 ] && grep -q "sign-apk: OK" <<<"$OUT" && [ -f "$T/out3.apk" ]; then
    pass "3 matching digest: OK, output file present"
else
    fail "3 matching digest: rc $RC: $OUT"
fi

# ---- case 4: GL_NEW_KEY=1 and keytool fails -> no password file left behind -----------------
H="$T/home4"; mkdir -p "$H"
run "$H" "$PIN_A" "$T/out4.apk" GL_NEW_KEY=1 STUB_KEYTOOL_FAIL=1
if [ $RC -ne 0 ] && [ ! -e "$H/.greenline-keys/keystore.properties" ] && [ -z "$(ls -A "$H/.greenline-keys" 2>/dev/null)" ]; then
    pass "4 new key, keytool fails: no keystore.properties left"
else
    fail "4 new key, keytool fails: rc $RC, left: $(ls -A "$H/.greenline-keys" 2>/dev/null | tr '\n' ' ')"
fi

# ---- case 5: no pin file -> stop, no output file -------------------------------------------
rm -f "$T/tools/release-cert.sha256"
H="$T/home5"; home_with_key "$H"
run "$H" "$PIN_A" "$T/out5.apk"
if [ $RC -ne 0 ] && [ ! -e "$T/out5.apk" ]; then
    pass "5 no pin file: stops, no output file"
else
    fail "5 no pin file: rc $RC, output $( [ -e "$T/out5.apk" ] && echo written || echo absent)"
fi

# ---- case 6: pin file that is not one 64-hex digest -> stop, no output file ------------------
# (a test for existing behaviour: sign-apk.sh already stops on these)
H="$T/home6"; home_with_key "$H"
PIN_63=$(printf 'a%.0s' $(seq 63))
BAD6=""
for bad in xyz "$PIN_63"; do
    printf '%s\n' "$bad" >"$T/tools/release-cert.sha256"
    rm -f "$T/out6.apk"
    run "$H" "$PIN_A" "$T/out6.apk"
    if [ $RC -eq 0 ] || [ -e "$T/out6.apk" ] || ! grep -qF "does not hold one SHA-256 digest" <<<"$OUT"; then
        BAD6="$BAD6 [${#bad} chars: rc $RC, output $( [ -e "$T/out6.apk" ] && echo written || echo absent): $OUT]"
    fi
done
if [ -z "$BAD6" ]; then
    pass "6 malformed pin (xyz, 63 hex): stops, no output file, says not one digest"
else
    fail "6 malformed pin:$BAD6"
fi
echo "test-sign: $NP pass, $NF fail"
[ $NF -eq 0 ] && echo "test-sign: PASS" || { echo "test-sign: FAIL"; exit 1; }
