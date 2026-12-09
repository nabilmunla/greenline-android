#!/bin/bash
# Config checks: app/src-tauri/tauri.conf.json (recent-file thumbnails are data: images), and what stays on the phone
# (TL.27: Recents, thumbnails, the journals of unsaved work and the save folders are excluded from cloud backup and
# from device-to-device transfer).
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
python3 - <<'PY'
import json, sys
import xml.etree.ElementTree as ET
csp = json.load(open("app/src-tauri/tauri.conf.json"))["app"]["security"]["csp"]
d = {}
for part in csp.split(";"):
    w = part.split()
    if w: d[w[0]] = w[1:]
fails = []
img = d.get("img-src", d.get("default-src", []))
if "data:" not in img: fails.append("img-src does not allow data: (recent-file thumbnails are blocked)")
if "'self'" not in img: fails.append("img-src does not allow 'self'")
for k, v in d.items():
    if "*" in v or "'unsafe-eval'" in v: fails.append(k + " is too open")
    if k != "img-src" and "data:" in v: fails.append(k + " allows data:")

# Where they really are (seen on the emulator, TL.27): <data dir>/journal and <data dir>/save (Tauri's app data
# folder is the app's data folder itself: domain "root"); files/gl_save, files/gl_thumbs (domain "file").
MAIN = "app/src-tauri/gen/android/app/src/main/"
STAY = [("sharedpref", "gl_recents.xml"), ("file", "gl_thumbs/"), ("root", "journal/"), ("root", "save/"), ("file", "gl_save/")]
rules = ET.parse(MAIN + "res/xml/data_extraction_rules.xml").getroot()
for part in ("cloud-backup", "device-transfer"):
    sect = rules.find(part)
    have = set() if sect is None else {(e.get("domain"), e.get("path")) for e in sect.findall("exclude")}
    for domain, path in STAY:
        if (domain, path) not in have: fails.append("%s does not exclude %s %s" % (part, domain, path))
man = open(MAIN + "AndroidManifest.xml").read()
if 'android:allowBackup="false"' not in man: fails.append("the manifest does not set allowBackup false")
if 'android:dataExtractionRules="@xml/data_extraction_rules"' not in man: fails.append("the manifest does not use the extraction rules")
for f in fails: print("FAIL:", f)
print("test-config:", "FAIL" if fails else "PASS")
sys.exit(1 if fails else 0)
PY
