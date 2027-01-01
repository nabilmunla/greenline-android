#!/usr/bin/env python3
"""TL.14 part 3: the hard cases of saving, and the steps of the phone check (PLAN-TOOLS section 8) that an emulator can
do, with the SHIPPED test APK (arm64, translated by the x86_64 image).

  python3 -I -B tools/emu/emu.py selftest      offline parts only (no emulator)
  python3 -I -B tools/emu/emu.py all           start, every case, stop (the emulator is stopped whatever happens)
  python3 -I -B tools/emu/emu.py start | stop  by hand, while a case is being worked on
  python3 -I -B tools/emu/emu.py <case>        one case, emulator already up: install, share, password, into, kill-half, kill-whole,
        kill-second, copy-kill, changed, keyboard, steps-mark, steps-into, steps-desktop, steps-set

  GL_APK, GL_OLD_APK    another build under test, another 0.1.16 (both signed with the same key)
  GL_EMU_OUT            where files and screenshots go (default ~/gl-emu/out)

Needs: ~/Android/Sdk with the emulator, platform-tools and system-images;android-35;google_apis;x86_64 in an AVD named
"gltest"; the user in the kvm group; corpus/set.pdf (tools/mkcorpus.py) for steps-set; for steps-desktop,
gl-desktop.pdf in GL_EMU_OUT, made by desktop-bridge.ts (see there). An emulator result is not a phone result: speed,
touch and other apps are the phone's.

Rules: never without KVM (-accel on, and a check first: no slow fallback); 4 cores, 2 GB for the guest (a 3 GB guest
made the process hold 4.8 GB; with 2 GB it holds about 3.9 GB after a case and up to 4.4 GB in the long steps cases,
so "all" restarts it before a case when it is over 3.7 GB and prints the peak of each case); synthetic files only;
numbers and fixed sentences only in the output. After such a restart "all" installs the build under test afresh (a
"pm clear" right after one boot failed in one run, and the app left from an earlier run may be another build).

How a kill is made: a loop on the device (root, shell builtins only) waits for the real marker and then sends SIGKILL to
the app, so the marker, the backup, the private temp file and the journals are the app's own. The original is then put
into the exact state the case is about (half or all of the new tail, taken from the app's own temp file), because the
window itself is too short to hit the middle of a small tail reliably. Both the state found and the state planted are
printed.
"""
import hashlib, os, random, re, subprocess, sys, time
import xml.etree.ElementTree as ET

HOME = os.path.expanduser('~')
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
SDK = HOME + '/Android/Sdk'
ADB = SDK + '/platform-tools/adb'
SERIAL = 'emulator-5580'
PKG = 'com.greenline.android'
OLD_APK = os.environ.get('GL_OLD_APK', REPO + '/dist/greenline-0.1.16.apk')
NEW_APK = REPO + '/dist/greenline-0.2.0-test1.apk'
NEW_SHA = 'fd5da459fef525c882b532bfbf90f49715144eecde1bbc0ed444e3f01b28ee1c'  # the APK the owner has
APK = os.environ.get('GL_APK', NEW_APK)  # the build under test: the owner's test APK unless told otherwise
OUT = os.environ.get('GL_EMU_OUT', HOME + '/gl-emu/out')
DL = '/sdcard/Download'
PUT_BACK = 'The last save did not finish. The original is unchanged. Your markups are still here.'
LAST_SAVE = 'The last save did not finish.'
SAVED_INTO = 'Saved into the original.'
SAVED_COPY = 'Saved a marked copy in Downloads/Greenline.'
CHANGED = 'The original was changed by another app since you opened it. Saved a marked copy instead.'


class Fail(Exception):
    pass


def check(ok, what):
    print(('  ok   ' if ok else '  FAIL ') + what, flush=True)
    if not ok:
        raise Fail(what)


SOFT = []  # app faults found by a case that can go on: they fail the case at its end


def soft(ok, what):
    print(('  ok   ' if ok else '  FAIL ') + what, flush=True)
    if not ok:
        SOFT.append(what)


def sha(b):
    return hashlib.sha256(b).hexdigest()


# ---------------------------------------------------------------- synthetic files and markers (offline)

def make_pdf(filler_mb, seed):
    """Two plain landscape sheets and one unused object of incompressible bytes (so the file has a real size)."""
    fill = random.Random(seed).randbytes(int(filler_mb * 1e6))
    page = b'0 0 0 RG 1 w 50 50 742 495 re S 100 300 m 400 300 l S\n'
    objs = [b'<< /Type /Catalog /Pages 2 0 R >>', b'<< /Type /Pages /Count 2 /Kids [4 0 R 5 0 R] >>',
            b'<< /Length %d >>\nstream\n' % len(page) + page + b'\nendstream',
            b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Contents 3 0 R >>',
            b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] /Contents 3 0 R >>',
            b'<< /Length %d >>\nstream\n' % len(fill) + fill + b'\nendstream']
    return assemble(objs)


def assemble(objs):
    out, offs = bytearray(b'%PDF-1.7\n%\xe2\xe3\xcf\xd3\n'), []
    for i, o in enumerate(objs):
        offs.append(len(out))
        out += b'%d 0 obj\n' % (i + 1) + o + b'\nendobj\n'
    x = len(out)
    out += b'xref\n0 %d\n0000000000 65535 f \n' % (len(objs) + 1) + b''.join(b'%010d 00000 n \n' % o for o in offs)
    out += b'trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n' % (len(objs) + 1, x)
    return bytes(out)


def rc4(key, data):
    s, j, out = list(range(256)), 0, bytearray()
    for i in range(256):
        j = (j + s[i] + key[i % len(key)]) % 256
        s[i], s[j] = s[j], s[i]
    i = j = 0
    for c in data:
        i = (i + 1) % 256
        j = (j + s[i]) % 256
        s[i], s[j] = s[j], s[i]
        out.append(c ^ s[(s[i] + s[j]) % 256])
    return bytes(out)


def lock_pdf(pdf, password, owner=b'owner-pw'):
    """One of our synthetic files, locked by the PDF standard's 128-bit RC4 (ISO 32000-1, 7.6.3: revision 3), written here
    and not by MuPDF. The files hold no strings, only streams."""
    md5 = lambda b: hashlib.md5(b).digest()
    fill = bytes.fromhex('28BF4E5E4E758A4164004E56FFFA01082E2E00B6D0683E802F0CA9FE6453697A')
    pad = lambda p: (p + fill)[:32]
    fid, perm = md5(pdf), (-4 & 0xffffffff).to_bytes(4, 'little')
    def many(b):
        for _ in range(50):
            b = md5(b)
        return b
    def turns(key, b):
        for i in range(20):
            b = rc4(bytes(k ^ i for k in key), b)
        return b
    o = turns(many(md5(pad(owner))), pad(password))
    key = many(md5(pad(password) + o + perm + fid))
    u = turns(key, md5(fill + fid)) + bytes(16)
    objs = re.findall(rb'(\d+) 0 obj\n(.*?)\nendobj\n', pdf, re.S)
    done = []
    for n, body in objs:
        m = re.match(rb'(.*\nstream\n)(.*)(\nendstream)$', body, re.S)
        done.append(m[1] + rc4(md5(key + int(n).to_bytes(3, 'little') + b'\0\0'), m[2]) + m[3] if m else body)
    done.append(b'<< /Filter /Standard /V 2 /R 3 /Length 128 /P -4 /O <%s> /U <%s> >>' % (o.hex().encode(), u.hex().encode()))
    out = assemble(done)
    ids = fid.hex().encode()
    return out.replace(b' /Root 1 0 R >>', b' /Root 1 0 R /Encrypt %d 0 R /ID [<%s> <%s>] >>' % (len(done), ids, ids))


def read_marker(text):
    """saveback.rs Marker: the fields, None if torn or altered."""
    body, sep, chk = text.rpartition('check ')
    if not sep or chk.strip() != sha(body.encode()):
        return None
    l = body.splitlines()
    old, new = l[4].split(), l[5].split()
    return dict(base=int(l[2].split()[1]), old_len=int(old[1]), old_sha=old[2], new_len=int(new[1]), new_sha=new[2])


def killed_state(before, temp, base, kind):
    """The original as a kill leaves it: `half` or `whole` of the new tail written at the base over what was there."""
    new = temp[base:]
    n = len(new) // 2 if kind == 'half' else len(new)
    b = bytearray(before)
    b[base:base + n] = new[:n]
    return bytes(b)


# ---------------------------------------------------------------- device

def adb(*a, check_rc=True, timeout=300, binary=False):
    r = subprocess.run([ADB, '-s', SERIAL, *a], capture_output=True, timeout=timeout)
    if check_rc and r.returncode:
        raise Fail('adb %s: exit %d %s' % (a[0], r.returncode, r.stderr.decode(errors='replace')[:200]))
    return r.stdout if binary else r.stdout.decode(errors='replace')


def sh(cmd, **k):
    return adb('shell', cmd, **k)


def pull(path):
    return adb('exec-out', 'cat "%s"' % path, binary=True, timeout=600)


def put(data, path):
    """Write in place (the file's inode, owner and MediaStore row stay)."""
    t = OUT + '/put.tmp'
    open(t, 'wb').write(data)
    adb('push', t, '/data/local/tmp/put.tmp', timeout=600)
    sh('cat /data/local/tmp/put.tmp > "%s"; rm /data/local/tmp/put.tmp; sync' % path)
    os.remove(t)


def exists(path):
    return 'YES' in sh('[ -e "%s" ] && echo YES || true' % path)


def kvm_ready():
    return os.access('/dev/kvm', os.R_OK | os.W_OK)


def start():
    if not kvm_ready():
        raise Fail('KVM is not usable by this user (kvm group): not starting an unaccelerated emulator')
    os.makedirs(OUT, exist_ok=True)
    log = open(OUT + '/emulator.log', 'w')
    subprocess.Popen([SDK + '/emulator/emulator', '-avd', 'gltest', '-port', '5580', '-no-window', '-no-audio', '-no-boot-anim',
                      '-no-snapshot', '-no-metrics', '-gpu', 'swiftshader_indirect', '-accel', 'on', '-cores', '4', '-memory', '2048'],
                     stdout=log, stderr=subprocess.STDOUT, start_new_session=True)
    t0 = time.time()
    while time.time() - t0 < 300:
        try:
            if sh('getprop sys.boot_completed', check_rc=False, timeout=20).strip() == '1':
                break
        except subprocess.TimeoutExpired:
            pass
        time.sleep(3)
    else:
        raise Fail('the emulator did not boot in 300 s (see out/emulator.log)')
    adb('root', check_rc=False)
    time.sleep(3)
    adb('wait-for-device')
    for s in ('window_animation_scale', 'transition_animation_scale', 'animator_duration_scale'):
        sh('settings put global %s 0' % s)
    sh('settings put system screen_off_timeout 1800000; input keyevent KEYCODE_WAKEUP; wm dismiss-keyguard')
    release_cache()
    print('booted in %.0f s: Android %s, ABIs %s, %s' % (time.time() - t0, sh('getprop ro.build.version.release').strip(),
          sh('getprop ro.product.cpu.abilist').strip(), sh('id -u').strip() == '0' and 'root' or 'NOT root'), flush=True)


def rss_mb():
    """Memory the emulator process really holds."""
    for p in os.listdir('/proc'):
        try:
            if p.isdigit() and b'qemu-system' in open('/proc/%s/cmdline' % p, 'rb').read():
                return int(re.search(r'VmRSS:\s+(\d+)', open('/proc/%s/status' % p).read()).group(1)) // 1024
        except OSError:
            pass
    return 0


def release_cache():
    """The system image's pages stay cached in WSL (2 GB and more) and the PC is short of memory: give them back."""
    for top in (SDK + '/system-images', SDK + '/emulator', HOME + '/.android/avd'):
        for d, _, fs in os.walk(top):
            for f in fs:
                try:
                    fd = os.open(d + '/' + f, os.O_RDONLY)
                    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                    os.close(fd)
                except OSError:
                    pass


def stop():
    try:
        adb('emu', 'kill', check_rc=False, timeout=30)
    except subprocess.TimeoutExpired:
        pass
    for _ in range(30):
        if subprocess.run(['pgrep', '-f', 'qemu-system.*gltest'], capture_output=True).returncode:
            print('emulator stopped', flush=True)
            return
        time.sleep(1)
    print('EMULATOR STILL RUNNING', flush=True)


# ---------------------------------------------------------------- screen

def nodes():
    for _ in range(5):
        sh('uiautomator dump /data/local/tmp/u.xml', check_rc=False)
        raw = pull('/data/local/tmp/u.xml')
        try:
            root = ET.fromstring(raw)
        except ET.ParseError:
            time.sleep(1)
            continue
        out = []
        for n in root.iter('node'):
            b = list(map(int, re.findall(r'-?\d+', n.get('bounds', ''))))
            if len(b) == 4 and b[2] > b[0] and b[3] > b[1]:
                out.append(((n.get('text') or n.get('content-desc') or '').strip(), b, n.get('package')))
        return out
    raise Fail('no screen dump')


def shot(name):
    open('%s/%s.png' % (OUT, name), 'wb').write(adb('exec-out', 'screencap -p', binary=True))


def red(box):
    """How many pixels of the markup red (0.86 0.15 0.15) the screen shows in a box: whether a markup is DRAWN, not only
    said to be there."""
    raw = adb('exec-out', 'screencap', binary=True)
    w, h = int.from_bytes(raw[:4], 'little'), int.from_bytes(raw[4:8], 'little')
    px = raw[len(raw) - w * h * 4:]
    n = 0
    for y in range(max(box[1], 0), min(box[3], h)):
        row = px[(y * w + box[0]) * 4:(y * w + box[2]) * 4]
        n += sum(1 for i in range(0, len(row), 4) if row[i] > 190 and row[i + 1] < 90 and row[i + 2] < 90)
    return n


def find(text, exact=True, pkg=None):
    return [b for t, b, p in nodes() if t and (t == text if exact else text in t) and (pkg is None or p == pkg)]


def wait(text, exact=True, secs=30, pkg=None):
    t0 = time.time()
    while True:
        f = find(text, exact, pkg)
        if f:
            return f
        if time.time() - t0 > secs:
            shot('missing')
            raise Fail('not on screen after %d s: %r' % (secs, text))
        time.sleep(0.5)


def tap(text, exact=True, which=0, secs=30, pkg=None):
    b = wait(text, exact, secs, pkg)[which]
    sh('input tap %d %d' % ((b[0] + b[2]) // 2, (b[1] + b[3]) // 2))
    time.sleep(0.7)


def launch():
    sh('am start -W -n %s/.MainActivity' % PKG)
    wait('Open PDF', pkg=PKG, secs=60)
    time.sleep(2)


def pid():
    return sh('pidof %s || true' % PKG).strip()


def kill_app():
    sh('am force-stop %s' % PKG)


def open_by_picker(name):
    tap('Open PDF', pkg=PKG)
    time.sleep(2)
    if not find(name):
        # DocumentsUI may open on "Recent": go to Downloads through its drawer
        tap('Show roots')
        tap('Downloads', which=-1)
    tap(name)
    opened()
    time.sleep(2)


HIDE = 4.0  # s: the viewer's bars (viewer.js CHROME_HIDE_MS) are surely hidden again after this


def opened():
    wait('Go to page', pkg=PKG, secs=60)  # (on the page even when the bars are hidden)
    time.sleep(2)


def where(text, secs=30):
    """Where a button of the viewer's bars is. They hide by themselves and a tap on the sheet toggles them, so: let them
    hide, tap the sheet, look."""
    t0 = time.time()
    while time.time() - t0 < secs:
        time.sleep(HIDE)
        sh('input tap 540 1900')
        time.sleep(0.6)
        for b in find(text, pkg=PKG):
            if b[3] - b[1] > 60:
                return (b[0] + b[2]) // 2, (b[1] + b[3]) // 2
    shot('missing')
    raise Fail('not in the viewer bars: %r' % text)


def vtap(text):
    x, y = where(text)
    time.sleep(HIDE)
    sh('input tap 540 1900; sleep 0.9; input tap %d %d' % (x, y))
    time.sleep(0.8)

def draw(dy):
    vtap('Markup')
    w, h = map(int, re.findall(r'(\d+)x(\d+)', sh('wm size'))[-1])
    y = h // 2 + dy
    sh('input swipe %d %d %d %d 400' % (w * 3 // 10, y, w * 7 // 10, y))
    time.sleep(1)
    tap('Done', pkg=PKG)
    time.sleep(1)


def save(how):
    vtap('Save')
    tap('Save into the original' if how == 'into' else 'Save a copy', exact=False, pkg=PKG)
    b = find('Save', pkg=PKG)
    b = max(b, key=lambda r: r[1])  # the sheet's button, not the top bar's
    sh('input tap %d %d' % ((b[0] + b[2]) // 2, (b[1] + b[3]) // 2))


# ---------------------------------------------------------------- the app's private files

def data_dir():
    d = sh('find /data/data/%s -type d -name journal | head -1' % PKG).strip()
    check(bool(d), "the app's private folder found")
    return d[:-len('/journal')]


def arm(cond, then):
    """A loop on the device, started before the tap: waits (builtins only) for `cond`, then runs `then`."""
    p = pid()
    check(p.isdigit(), 'the app is running')
    return subprocess.Popen([ADB, '-s', SERIAL, 'shell', 'P=%s; while ! { %s; }; do :; done; %s' % (p, cond, then)],
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)


def finish(p, secs, what):
    try:
        p.wait(secs)
    except subprocess.TimeoutExpired:
        p.kill()
        raise Fail('the device loop never saw: ' + what)


def steps_pdf():
    """Sheet 1: a "printed" 10.583 m dimension (300 pt at 1:100) and a 200 x 100 pt room. Sheet 2: the same dimension on a
    sheet stored turned (/Rotate 90), up-down as stored."""
    font = b'<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>'
    p1 = (b'0 0 0 RG 1 w 30 30 782 535 re S 100 300 m 400 300 l S 100 290 m 100 310 l S 400 290 m 400 310 l S '
          b'450 350 200 100 re S BT /F1 12 Tf 215 306 Td (10.583 m) Tj ET')
    p2 = b'0 0 0 RG 1 w 30 30 782 535 re S 100 300 m 400 300 l S BT /F1 12 Tf 215 306 Td (10.583 m) Tj ET'
    st = lambda s: b'<< /Length %d >>\nstream\n' % len(s) + s + b'\nendstream'
    pg = lambda c, x: b'<< /Type /Page /Parent 2 0 R /MediaBox [0 0 842 595] %s/Resources << /Font << /F1 3 0 R >> >> /Contents %d 0 R >>' % (x, c)
    return assemble([b'<< /Type /Catalog /Pages 2 0 R >>', b'<< /Type /Pages /Count 2 /Kids [6 0 R 7 0 R] >>', font, st(p1), st(p2),
                     pg(4, b''), pg(5, b'/Rotate 90 ')])


def fresh(name, mb, seed):
    """Clean app data (and the copies of an earlier case), one synthetic file in Downloads."""
    sh('pm clear %s' % PKG)
    sh('rm -rf %s/Greenline %s/gl-*.pdf; mkdir -p %s' % (DL, DL, DL))
    pdf = make_pdf(mb, seed) if mb else steps_pdf()
    t = '%s/%s' % (OUT, name)
    open(t, 'wb').write(pdf)
    adb('push', t, '%s/%s' % (DL, name), timeout=600)
    scan()
    check(sha(pull('%s/%s' % (DL, name))) == sha(pdf), '%s on the device: %d B, sha %s' % (name, len(pdf), sha(pdf)[:16]))
    return pdf


SHEET = (0, 860, 1080, 1600)  # a landscape sheet at Fit on this screen


def restored(name):
    """The file opened from Recents: the unsaved markups are back."""
    tap(name, exact=False, pkg=PKG)
    wait('Unsaved markups restored', exact=False, pkg=PKG, secs=40)
    check(True, 'opened from Recents: "Unsaved markups restored"')
    time.sleep(2)
    n = red(SHEET)
    soft(n > 200, 'and the markups are drawn on the sheet (%d red pixels)' % n)


# ---------------------------------------------------------------- cases

def case_install():
    print('CASE install 0.2.0-test1 over 0.1.16, Recents kept')
    b = open(APK, 'rb').read()
    print('  APK under test: %d B, sha %s (%s)' % (len(b), sha(b)[:16], 'the owner\'s test APK' if sha(b) == NEW_SHA else 'NOT the owner\'s test APK: another build'))
    adb('uninstall', PKG, check_rc=False)
    adb('install', OLD_APK, timeout=600)
    fresh('gl-old.pdf', 1, 1)
    launch()
    open_by_picker('gl-old.pdf')
    kill_app()
    launch()
    check(bool(find('gl-old', exact=False, pkg=PKG)), '0.1.16: the file is in Recents')
    kill_app()
    check('Success' in adb('install', '-r', APK, timeout=600), 'adb install -r of the test APK')
    d = sh('dumpsys package %s' % PKG)
    ver = re.search(r'versionCode=(\d+)', d).group(1), re.search(r'versionName=(\S+)', d).group(1), re.search(r'primaryCpuAbi=(\S+)', d).group(1)
    check(int(ver[0]) > 1016 and ver[2] == 'arm64-v8a','installed: versionCode %s, %s, runs as %s' % ver)
    launch()
    check(bool(find('gl-old', exact=False, pkg=PKG)), 'after the update: the file is still in Recents')
    tap('gl-old', exact=False, pkg=PKG)
    opened()
    check(True, 'and it opens from there')
    kill_app()


def into_once(name, before, base, n):
    """A good save into the original. Keeps a hard link of the private temp file to compare with."""
    d, f = data_dir(), '%s/%s' % (DL, name)
    sh('rm -f %s/save/keep.tmp' % d)
    w = arm('[ -s %s/save/into.marker ]' % d, 'ln %s/save/save.tmp %s/save/keep.tmp' % (d, d))
    save('into')
    wait(SAVED_INTO, exact=False, pkg=PKG, secs=60)
    finish(w, 5, 'into.marker')
    now, temp = pull(f), pull('%s/save/keep.tmp' % d)
    check(sha(now[:base]) == sha(before[:base]), 'save %d: sha of the first %d bytes unchanged' % (n, base))
    check(sha(now) == sha(temp), 'save %d: the file (%d B) = the private temp file' % (n, len(now)))
    time.sleep(1)
    left = [x for x in ('into.marker', 'into.backup', 'save.tmp') if exists('%s/save/%s' % (d, x))]
    check(not left and not sh('find /data/data/%s -path "*gl_save/marker" | head -1' % PKG).strip(), 'save %d: no marker, backup or temp file left' % n)
    sh('rm -f %s/save/keep.tmp' % d)
    return now


def case_into():
    print('CASE save into the original twice in one session')
    pdf = fresh('gl-into.pdf', 3, 2)
    launch()
    open_by_picker('gl-into.pdf')
    draw(0)
    one = into_once('gl-into.pdf', pdf, len(pdf), 1)
    draw(80)
    two = into_once('gl-into.pdf', pdf, len(pdf), 2)
    check(one != two, 'the second save changed the tail')
    kill_app()
    launch()
    check(not find(LAST_SAVE, exact=False, pkg=PKG), 'the next start says nothing (R2)')
    kill_app()


def case_kill(kind):
    print('CASE killed between the marker and its clearing: ' + kind)
    name = 'gl-%s.pdf' % kind
    f = '%s/%s' % (DL, name)
    pdf = fresh(name, 3, {'half': 3, 'whole': 4, 'second': 5}[kind])
    launch()
    open_by_picker(name)
    before, base = pdf, len(pdf)
    if kind == 'second':
        draw(-80)
        before = into_once(name, pdf, base, 1)
    for attempt in range(1, 6):
        draw(attempt * 40)
        d = data_dir()
        w = arm('[ -s %s/save/into.marker ]' % d, 'kill -9 $P; sleep 0.3')
        save('into')
        finish(w, 60, 'into.marker')
        if exists('%s/save/into.marker' % d):
            break
        print('  (attempt %d: the save finished before the kill; again)' % attempt)
        launch()
        tap(name, exact=False, pkg=PKG)
        opened()
        # the save was whole, and this is a new session: its length now is the base
        before = pull(f)
        base = len(before)
        check(kind != 'second', 'a second save of the same session is needed for this state')
    else:
        raise Fail('the kill never landed inside the window')
    check(not pid(), 'the app is dead')
    m = read_marker(pull('%s/save/into.marker' % d).decode())
    check(m is not None, 'BEFORE the restart the marker is there and whole: base %(base)d, old tail %(old_len)d, new tail %(new_len)d' % (m or dict(base=0, old_len=0, new_len=0)))
    backup, temp, found = pull('%s/save/into.backup' % d), pull('%s/save/save.tmp' % d), pull(f)
    check(m['base'] == base and sha(backup) == m['old_sha'] and backup == before[base:], 'the backup is what lay after the base (%d B)' % len(backup))
    check(sha(temp[base:]) == m['new_sha'], "the private temp file's tail is the marker's new tail")
    if kind == 'second':
        check(len(backup) > 0, 'the backup holds the first tail')
    same = 'as before' if found == before else 'the whole new file' if found == temp else 'part written'
    planted = killed_state(before, temp, base, 'whole' if kind == 'whole' else 'half')
    put(planted, f)
    check(sha(pull(f)) == sha(planted) and planted != before, 'found after the kill: %s; planted: %s of the new tail, %d B, sha %s' % (same, 'all' if kind == 'whole' else 'half', len(planted), sha(planted)[:16]))
    launch()
    wait(PUT_BACK, pkg=PKG, secs=40)
    check(len(find(LAST_SAVE, exact=False, pkg=PKG)) == 1, 'after the start: the PUT_BACK line, once')
    now = pull(f)
    check(sha(now) == sha(before), 'sha before the save %s = after the restart %s' % (sha(before)[:16], sha(now)[:16]))
    check(not exists('%s/save/into.marker' % d) and not exists('%s/save/into.backup' % d), 'marker and backup gone')
    restored(name)
    shot('restored-' + kind)
    kill_app()
    launch()
    check(not find(LAST_SAVE, exact=False, pkg=PKG), 'the start after that says nothing')
    kill_app()


def case_copy_kill():
    print('CASE the copy save killed while it copies')
    name = 'gl-copy.pdf'
    pdf = fresh(name, 60, 6)
    launch()
    open_by_picker(name)
    draw(0)
    mk = sh('find /data/data/%s -type d -name gl_save | head -1' % PKG).strip()
    if not mk:
        mk = '/data/data/%s/files/gl_save' % PKG
    for attempt in range(1, 6):
        w = arm('[ -s %s/marker ] && { read a; read b; } < %s/marker && [ "$b" = COPYING ]' % (mk, mk), 'sleep 0.03; kill -9 $P; sleep 0.3')
        save('copy')
        finish(w, 60, 'marker COPYING')
        lines = pull(mk + '/marker').decode(errors='replace').splitlines() if exists(mk + '/marker') else []
        if len(lines) > 1 and lines[1] == 'COPYING':
            break
        print('  (attempt %d: the copy was finished before the kill; again)' % attempt)
        launch()
        tap(name, exact=False, pkg=PKG)
        opened()
        draw(attempt * 40)
    else:
        raise Fail('the kill never landed while copying')
    check(not pid(), 'the app is dead; the marker says COPYING before the restart')
    size = sh('find /data/media/0/Download/Greenline -type f -exec stat -c %s {} + 2>/dev/null || true').split()
    check(len(size) == 1 and 0 <= int(size[0]) < len(pdf), 'one hidden item, part written: %s of %d+ B' % (size, len(pdf)))
    launch()
    wait(LAST_SAVE, exact=False, pkg=PKG, secs=40)
    check(len(find(LAST_SAVE, exact=False, pkg=PKG)) == 1, 'after the start: the line, once')
    check(not sh('find /data/media/0/Download/Greenline -type f 2>/dev/null || true').strip(), 'no hidden or half file left')
    rows = sh("content query --uri content://media/external/file --projection _display_name --where \"relative_path='Download/Greenline/' AND _display_name LIKE '%marked%'\"", check_rc=False)
    check('Row:' not in rows, 'no MediaStore row left')
    check(sha(pull('%s/%s' % (DL, name))) == sha(pdf), 'the original is untouched')
    restored(name)
    kill_app()
    launch()
    check(not find(LAST_SAVE, exact=False, pkg=PKG), 'the start after that says nothing')
    kill_app()


def case_changed():
    print('CASE the file changed by another app while open')
    name = 'gl-changed.pdf'
    f = '%s/%s' % (DL, name)
    pdf = fresh(name, 3, 7)
    launch()
    open_by_picker(name)
    draw(0)
    sh('printf x >> %s; sync' % f)
    left = pull(f)
    check(left == pdf + b'x', 'one byte added with adb: %d B' % len(left))
    save('into')
    wait(CHANGED, pkg=PKG, secs=60)
    check(True, 'the "changed by another app" sentence')
    check(sha(pull(f)) == sha(left), 'the file is as that app left it')
    copies = sh('ls %s/Greenline' % DL).split('\n')
    check(len([c for c in copies if c.strip()]) == 1, 'one marked copy in Download/Greenline')
    kill_app()


# ---------------------------------------------------------------- the phone check's steps (PLAN-TOOLS section 8) that need no hand

def at(x, y, turned=False):
    """A point of steps_pdf's sheet (points, top-left origin, as shown, at Fit) -> screen."""
    s = 1080 / (595 if turned else 842)
    h = (842 if turned else 595) * s
    return round(x * s), round(128 + (2211 - h) / 2 + y * s)


def points(ps, turned=False):
    for x, y in ps:
        sh('input tap %d %d' % at(x, y, turned))
        time.sleep(0.8)


def swipe(a, b, ms=400):
    sh('input swipe %d %d %d %d %d' % (*at(*a), *at(*b), ms))
    time.sleep(1)


def pick_tool(name, family='Markup'):
    bar = [(t, b) for t, b, p in nodes() if p == PKG and t.startswith('Tool: ')][0]
    sh('input tap %d %d' % ((bar[1][0] + bar[1][2]) // 2, (bar[1][1] + bar[1][3]) // 2))
    time.sleep(0.7)
    if not find(name, pkg=PKG):
        tap('Measure' if family == 'Measure' else 'Markup tools', pkg=PKG, which=-1)
    tap(name, pkg=PKG, which=-1 if name != 'Area' else 0)


def rows():
    """The comments list's rows (synthetic texts only), and back to the tools."""
    bar = [(t, b) for t, b, p in nodes() if p == PKG and t.startswith('Tool: ')][0]
    sh('input tap %d %d' % ((bar[1][0] + bar[1][2]) // 2, (bar[1][1] + bar[1][3]) // 2))
    time.sleep(0.7)
    tap('Comments', pkg=PKG, which=-1)
    time.sleep(1.5)
    out = [t for t, b, p in nodes() if p == PKG and re.search(r'Page \d+$', t) and 'of' not in t]
    sh('input keyevent BACK')
    time.sleep(0.8)
    return out


def metres(rs, kind='Length'):
    return [float(m.group(1)) for r in rs if r.startswith(kind) for m in [re.search(r'(\d+\.\d+) m(?!²)', r)] if m]


def ime_top():
    """The keyboard's top edge on the screen, 0 when it is not up."""
    for l in sh('dumpsys window | grep -i "InsetsSource.*type=ime"').split('\n'):
        m = re.search(r'frame=\[(\d+),(\d+)\]\[(\d+),(\d+)\].*visible=true', l)
        if m and int(m.group(4)) > int(m.group(2)):
            return int(m.group(2))
    return 0


def type_above(button, text):
    """Type into the field just above utton (an empty field has no text to find it by)."""
    b = wait(button, pkg=PKG)[0]
    sh('input tap 400 %d' % (b[1] - 90))
    time.sleep(1.5)
    sh('input text ' + text)
    time.sleep(1)


def set_scale(label, where='This sheet'):
    tap('Set scale', pkg=PKG) if find('Set scale', pkg=PKG) else tap('1:', exact=False, pkg=PKG)
    tap(where, pkg=PKG)
    tap(label, pkg=PKG)
    time.sleep(1.5)


def recents_swipe():
    """The app swiped away from the recent-apps screen, as by hand."""
    sh('input keyevent KEYCODE_APP_SWITCH; sleep 2; input swipe 540 1300 540 200 150; sleep 2')


def scan():
    sh('content call --uri content://media --method scan_volume --arg external_primary', check_rc=False)
    time.sleep(2)


def open_with(name, app):
    """A file sent by another app, as by hand: the Files app, Downloads, the file, "Open with" `app`."""
    scan()
    sh('am start -W -a android.intent.action.VIEW_DOWNLOADS')
    time.sleep(3)
    if not find(name):
        tap('Greenline')  # the copies' folder
        time.sleep(1)
    tap(name)
    time.sleep(3)
    if find(app, exact=False):
        tap(app, exact=False)
        time.sleep(1)
    if find('Just once'):
        tap('Just once')
    time.sleep(4)

def desktop_reads(data, name):
    open('%s/%s' % (OUT, name), 'wb').write(data)


def case_steps_mark():
    print('STEPS 1-10, 20: measure, mark, save a copy, share, restore, a turned sheet')
    name = 'gl-steps.pdf'
    pdf = fresh(name, 0, 0)
    launch()
    open_by_picker(name)
    vtap('Markup')
    pick_tool('Length', 'Measure')
    set_scale('1:100')
    points([(100, 295), (400, 295)])
    m = metres(rows())
    check(len(m) == 1 and abs(m[0] - 10.583) < 0.06, 'step 2: the dimension printed 10.583 m measures %s m' % m)
    pick_tool('Area', 'Measure')
    points([(450, 145), (650, 145), (650, 245), (450, 245), (450, 145)])
    area = [r for r in rows() if '²' in r]
    check(len(area) == 1 and ' · P ' in area[0] and abs(float(re.search(r'([\d.]+) m²', area[0]).group(1)) - 24.89) < 0.4, 'step 4: the 24.89 m² room: %s' % area)
    pick_tool('Calibrate', 'Measure')
    points([(100, 295), (400, 295)])
    type_above('Auto', '5000')
    sh('input keyevent ENTER')
    time.sleep(1.5)
    m = metres(rows())
    check(len(m) == 1 and abs(m[0] - 5.0) < 0.04, 'step 3: calibrated to 5000 mm, the old measurement says %s m' % m)
    n = len(rows())
    pick_tool('Pen')
    swipe((100, 450), (300, 480))
    pick_tool('Arrow')
    points([(120, 100), (250, 150)])
    pick_tool('Cloud')
    points([(450, 380), (600, 480)])
    for tool, txt in (('Text', 'CHECK'), ('Note', 'NOTE')):
        pick_tool(tool)
        points([(350, 60 if tool == 'Text' else 420)])
        time.sleep(1)
        type_above('Add', txt)
        if ime_top():
            sh('input keyevent BACK')  # hides the keyboard
            time.sleep(1)
        tap('Add', pkg=PKG)
        time.sleep(1)
    rs = rows()
    check(len(rs) == n + 5 and any('CHECK' in r for r in rs) and any('NOTE' in r for r in rs), 'step 5: pen, arrow, cloud, text, note: %d more in the list' % (len(rs) - n))
    shot('step5')
    tap('Undo', pkg=PKG)
    tap('Undo', pkg=PKG)
    time.sleep(1)
    check(len(rows()) == n + 3, 'step 5: undo twice')
    tap('Redo', pkg=PKG)
    time.sleep(1)
    check(len(rows()) == n + 4, 'step 5: redo once')
    pick_tool('Select')
    points([(450, 430)])  # the cloud's left edge
    shot('step5-selected')
    swipe((450, 430), (480, 460), 700)
    shot('step5-moved')
    points([(185, 125)])  # the arrow
    tap('Delete', pkg=PKG)
    time.sleep(1)
    check(len(rows()) == n + 3, 'step 5: one deleted (the move is on the screenshots step5-selected / step5-moved)')
    tap('Done', pkg=PKG)
    where('Save')
    shot('step6-bar')
    t0 = time.time()
    save('copy')
    wait(SAVED_COPY, exact=False, pkg=PKG, secs=60)
    print('  (copy saved within %.0f s of the tap, the screen dump included: emulator time, not a phone\'s)' % (time.time() - t0))
    copies = [c for c in sh('ls %s/Greenline' % DL).split('\n') if c.strip()]
    check(copies == ['gl-steps (marked).pdf'] and sha(pull('%s/%s' % (DL, name))) == sha(pdf), 'steps 6, 7: one copy in Download/Greenline, the original unchanged')
    c = pull('%s/Greenline/%s' % (DL, copies[0]))
    check(c.startswith(pdf), 'the copy is the original and a tail of %d B' % (len(c) - len(pdf)))
    desktop_reads(c, 'step9-copy.pdf')
    vtap('Share')
    time.sleep(3)
    check(not find('Go to page', pkg=PKG), 'step 9: Share brings up the share sheet')
    shot('step9-share')
    sh('input keyevent BACK')
    time.sleep(1)
    # step 10
    vtap('Markup')
    pick_tool('Pen')
    swipe((500, 60), (700, 90))
    tap('Done', pkg=PKG)
    recents_swipe()
    check(not pid(), 'step 10: swiped away, the app is gone')
    launch()
    soft(bool([1 for x, b, p in nodes() if p == PKG and 'Unsaved markups' in x and '(marked)' in x]), 'step 10: the start screen marks the copy, which carries the work')
    restored('gl-steps (marked)')
    shot('step10')
    # step 20
    vtap('Next page')
    time.sleep(2)
    vtap('Markup')
    pick_tool('Length', 'Measure')
    set_scale('1:100')
    points([(300, 100), (300, 400)], turned=True)
    m = metres([r for r in rows() if r.endswith('Page 2')])
    check(len(m) == 1 and abs(m[0] - 10.583) < 0.06, 'step 20: the dimension printed 10.583 m on the turned sheet measures %s m' % m)
    shot('step20')
    kill_app()
    google_viewer('gl-steps (marked).pdf', 'step8-google-viewer')


def google_viewer(name, picture):
    """Another PDF program (Google's viewer, in the image's Drive): the markups are drawn there."""
    open_with(name, 'Drive PDF')
    time.sleep(6)
    shot(picture)
    n = red((0, 280, 1080, 2300))
    soft(n > 200, 'Google\'s PDF viewer draws the markups of %s (%d red pixels)' % (name.replace('gl-', ''), n))
    sh('am force-stop com.google.android.apps.docs; am force-stop com.google.android.documentsui')

OTHER_APP = 'This file came from another app and cannot be saved into. Saved a marked copy instead.'
READ_ONLY = 'Open this file once more with Open to allow saving into it. Saved a marked copy instead.'


def home():
    sh('input keyevent BACK')
    wait('Open PDF', pkg=PKG)
    time.sleep(1)


def when_saving(choice):
    tap('More options', pkg=PKG)
    tap('Settings', pkg=PKG)
    tap(choice, pkg=PKG)
    sh('input keyevent BACK')
    time.sleep(1)


def case_keyboard():
    print('CASE the keyboard and the sheets with a field (TL.14-F3)')
    name = 'gl-steps.pdf'
    fresh(name, 0, 0)
    launch()
    open_by_picker(name)
    vtap('Markup')
    pick_tool('Calibrate', 'Measure')
    points([(100, 295), (400, 295)])
    time.sleep(1)
    for what, buttons in (('length', ('mm', 'All sheets', 'Cancel', 'Set scale')), ('text', ('Cancel', 'Add'))):
        if what == 'text':
            if ime_top():
                sh('input keyevent BACK')
                time.sleep(1)
            tap('Cancel', pkg=PKG)
            pick_tool('Text')
            points([(350, 60)])
            time.sleep(1)
        type_above('Auto' if what == 'length' else 'Add', '5000' if what == 'length' else 'CHECK')
        top = ime_top()
        shot('keyboard-' + what)
        check(top > 0, 'the keyboard is up, from y %d' % top)
        for b in buttons:
            r = find(b, pkg=PKG)
            soft(bool(r) and r[-1][3] <= top, '%s sheet: "%s" is above the keyboard (%s)' % (what, b, r[-1][1:4:2] if r else 'not on screen'))
    if not SOFT:
        tap('Add', pkg=PKG)
        time.sleep(1.5)
        check(not ime_top(), 'the text is added and the keyboard gone')
        soft(any('CHECK' in r for r in rows()), 'the text box is in the list')
    kill_app()


def case_steps_into():
    print('STEPS 8, 11, 13, 16-19: save into the original, remembered, shared, from another app, an old Recents entry')
    adb('uninstall', PKG, check_rc=False)
    adb('install', OLD_APK, timeout=600)
    name = 'gl-spare.pdf'
    f = '%s/%s' % (DL, name)
    pdf = fresh(name, 0, 0)
    launch()
    open_by_picker(name)
    kill_app()
    check('Success' in adb('install', '-r', APK, timeout=600), 'the new APK over 0.1.16')
    launch()
    tap(name, exact=False, pkg=PKG)
    opened()
    draw(0)
    save('into')
    wait(READ_ONLY, pkg=PKG, secs=60)
    check(sha(pull(f)) == sha(pdf), 'step 19: an entry from 0.1.16: the sentence, the original unchanged')
    vtap('Open')
    time.sleep(2)
    tap(name) if find(name) else (tap('Show roots'), tap('Downloads', which=-1), tap(name))
    opened()
    draw(0)
    save('into')
    wait(SAVED_INTO, exact=False, pkg=PKG, secs=60)
    now = pull(f)
    check(now.startswith(pdf) and len(now) > len(pdf), 'step 19 / 13: opened once more with Open, it saves into the original (%d -> %d B)' % (len(pdf), len(now)))
    google_viewer(name, 'step13-google-viewer')
    launch()
    # 16
    tap(name, exact=False, pkg=PKG)
    opened()
    draw(60)
    vtap('Save')
    tap('Save into the original', exact=False, pkg=PKG)
    tap('Remember my choice', exact=False, pkg=PKG, which=-1)
    b = max(find('Save', pkg=PKG), key=lambda r: r[1])
    sh('input tap %d %d' % ((b[0] + b[2]) // 2, (b[1] + b[3]) // 2))
    wait(SAVED_INTO, exact=False, pkg=PKG, secs=60)
    draw(120)
    vtap('Save')
    wait(SAVED_INTO, exact=False, pkg=PKG, secs=60)
    check(True, 'step 16: remembered, the next save does not ask')
    # 17
    draw(-60)
    before = pull(f)
    copies = sh('ls -l %s/Greenline 2>/dev/null || true' % DL)  # (step 19 left one on purpose)
    vtap('Share')
    for _ in range(40):
        time.sleep(1)
        if not find('Go to page', pkg=PKG):
            break
    shot('step17-share')
    check(not find('Go to page', pkg=PKG) and len(pull(f)) > len(before), 'step 17: Share saves into the original first, then offers the share sheet')
    check(sh('ls -l %s/Greenline 2>/dev/null || true' % DL) == copies, 'step 17: and makes no extra copy (the same %d before and after)' % copies.count('.pdf'))
    sh('input keyevent BACK')
    time.sleep(1)
    draw(-120)
    recents_swipe()
    check(not pid(), 'step 17: one more markup, swiped away')
    launch()
    tap(name, exact=False, pkg=PKG)
    wait('Unsaved markups restored', exact=False, pkg=PKG, secs=40)
    check(True, 'step 17: that markup comes back')
    home()
    # 18 / 11
    g = '%s/gl-mail.pdf' % DL
    put(steps_pdf(), '/data/local/tmp/mail.pdf')
    sh('cp /data/local/tmp/mail.pdf %s' % g)
    kill_app()
    open_with('gl-mail.pdf', 'Greenline')
    opened()
    draw(0)
    vtap('Save')
    wait(OTHER_APP, pkg=PKG, secs=60)
    check(sha(pull(g)) == sha(steps_pdf()), 'step 18: a file from another app: the sentence, a copy, the file unchanged')
    kill_app()
    launch()
    when_saving('Ask each time')
    tap(name, exact=False, pkg=PKG)
    opened()
    draw(30)
    vtap('Save')
    check(bool(find('Save a copy', exact=False, pkg=PKG)), 'step 16: "Ask each time" in Settings brings the sheet back')
    kill_app()


def share_sheet(step, name):
    """Tap Share; Android's share sheet must come up and name the file (it can only read the name through the grant)."""
    vtap('Share')
    for _ in range(20):
        time.sleep(1)
        if not find('Go to page', pkg=PKG):
            break
    time.sleep(3)
    shot(step)
    seen = [t for t, _, p in nodes() if p != PKG and t]
    check(not find('Go to page', pkg=PKG) and seen, '%s: the share sheet is up' % step)
    print('  sheet: %s' % ' | '.join(seen)[:400], flush=True)
    check(any(name in t for t in seen), '%s: the sheet names %s' % (step, name))
    check('Greenline' not in seen, '%s: Greenline is not offered its own file' % step)


def print_reads(step):
    """From the share sheet into another app that needs no account: Android's Print. Its preview can only show the
    sheet count if that app could open the PDF through the grant."""
    tap('Print')
    t0 = time.time()
    while time.time() - t0 < 40:
        seen = [t for t, _, p in nodes() if p != PKG and t]
        if any(re.search(r'\b(1|2)\s*/\s*2\b|Page 1 of 2', t) for t in seen):
            break
        time.sleep(1)
    shot(step)
    print('  print: %s' % ' | '.join(seen)[:400], flush=True)
    check(any(re.search(r'\b(1|2)\s*/\s*2\b|Page 1 of 2', t) for t in seen), '%s: the other app opened the PDF (2 pages)' % step)
    for _ in range(3):
        sh('input keyevent BACK')
        time.sleep(0.5)


def case_share():
    """SH.1: Share without any markup."""
    print('SHARE: a file that is only read, from the picker, from Recents, from another app; after a save into the original')
    name = 'gl-share.pdf'
    f = '%s/%s' % (DL, name)
    pdf = fresh(name, 1, 7)
    launch()
    open_by_picker(name)
    share_sheet('share-picker', name)
    check(sha(pull(f)) == sha(pdf) and not exists(DL + '/Greenline'), 'share-picker: the file is unchanged and no copy was made')
    print_reads('share-picker-print')
    kill_app()
    launch()
    tap(name, exact=False, pkg=PKG)
    opened()
    share_sheet('share-recent', name)
    sh('input keyevent BACK')
    kill_app()
    open_with(name, 'Greenline')
    opened()
    share_sheet('share-incoming', name)
    check(sha(pull(f)) == sha(pdf) and not exists(DL + '/Greenline'), 'share-incoming: the file is unchanged and no copy was made')
    print_reads('share-incoming-print')
    kill_app()
    # the file goes while it is open: the sentence, no share sheet
    launch()
    tap(name, exact=False, pkg=PKG)
    opened()
    sh('rm %s' % f)
    scan()
    vtap('Share')
    wait('Could not share the file.', exact=False, pkg=PKG, secs=20)
    check(bool(find('Go to page', pkg=PKG)), 'share-gone: a deleted file: the sentence, no share sheet')
    kill_app()


PW = 'Gr33n-test'
ASKS = 'This PDF is locked. Enter its password.'


def type_password(pw):
    f = [b for t, b, p in nodes() if p == PKG and t in ('Show', 'Hide')][0]
    sh('input tap %d %d' % (f[0] - 200, (f[1] + f[3]) // 2))
    time.sleep(0.5)
    sh("input text '%s'" % pw)
    time.sleep(0.5)
    shot('password-sheet')
    b = max(find('Open', pkg=PKG), key=lambda r: r[1])  # the sheet's button, not the viewer's
    sh('input tap %d %d' % ((b[0] + b[2]) // 2, (b[1] + b[3]) // 2))


def dark(box):
    """Dark pixels of the sheet on screen: a blank white sheet has none."""
    raw = adb('exec-out', 'screencap', binary=True)
    w, h = int.from_bytes(raw[:4], 'little'), int.from_bytes(raw[4:8], 'little')
    px, n = raw[len(raw) - w * h * 4:], 0
    for y in range(box[1], box[3]):
        row = px[(y * w + box[0]) * 4:(y * w + box[2]) * 4]
        n += sum(1 for i in range(0, len(row), 4) if row[i] < 110 and row[i + 1] < 110 and row[i + 2] < 110)
    return n


def case_password():
    """PW.1: a file locked with a password."""
    print('PASSWORD: from the picker, Recents and another app; marked and saved still locked; nothing of the password kept')
    name = 'gl-locked.pdf'
    f = '%s/%s' % (DL, name)
    fresh(name, 0, 0)
    pdf = lock_pdf(steps_pdf(), PW.encode())
    put(pdf, f)
    scan()
    check(sha(pull(f)) == sha(pdf), 'the locked file is on the device (%d B)' % len(pdf))
    sh('logcat -c')
    launch()
    tap('Open PDF', pkg=PKG)
    time.sleep(2)
    if not find(name):
        tap('Show roots')
        tap('Downloads', which=-1)
    tap(name)
    wait(ASKS, pkg=PKG)
    check(not find('Go to page', pkg=PKG), 'picker: it asks, no white sheet')
    type_password('wrong')
    time.sleep(4)
    shot('password-wrong')
    # (read off the picture: the WebView may leave a fresh alert out of the screen dump)
    raw = adb('exec-out', 'screencap', binary=True)
    w, px = int.from_bytes(raw[:4], 'little'), raw[len(raw) - int.from_bytes(raw[:4], 'little') * int.from_bytes(raw[4:8], 'little') * 4:]
    said = sum(1 for i in range(w * 500 * 4, w * 1100 * 4, 4) if px[i:i + 3] == b'\xff\xab\x91')
    print('  the sentence in the screen dump: %s' % bool(find('Wrong password', exact=False, pkg=PKG)), flush=True)
    check(said > 200 and bool(find(ASKS, pkg=PKG)), 'a wrong password: told so (%d pixels of the red sentence), asked again' % said)
    type_password(PW)
    opened()
    time.sleep(6)
    shot('password-open')
    n = dark((60, 880, 1020, 1580))
    check(n > 500, 'the right password: the drawing is on screen (%d dark pixels)' % n)
    draw(0)
    save('copy')
    wait(SAVED_COPY, exact=False, pkg=PKG, secs=60)
    c = pull('%s/Greenline/gl-locked (marked).pdf' % DL)
    check(c.startswith(pdf) and len(c) > len(pdf) and sha(pull(f)) == sha(pdf), 'a marked copy: the original plus a tail; the original unchanged')
    kill_app()
    launch()
    thumb = sh("find /data/data/%s/files/gl_thumbs -type f 2>/dev/null | wc -l" % PKG).strip()
    check(thumb == '0', 'no picture of it is kept for Recent')
    def tap_original():  # (the list reorders at each open: look again; the row, not its "Options for" button)
        b = [b for t, b, p in nodes() if p == PKG and t.startswith(name)][-1]
        sh('input tap %d %d' % ((b[0] + b[2]) // 2, (b[1] + b[3]) // 2))
    tap_original()
    wait(ASKS, pkg=PKG)
    sh('input keyevent BACK')  # the keyboard
    time.sleep(1)
    if find(ASKS, pkg=PKG):
        sh('input keyevent BACK')
    wait('Open PDF', pkg=PKG)
    check(not find(ASKS, pkg=PKG), 'Recents: it asks; Back gives up and shows the start screen')
    tap_original()
    wait(ASKS, pkg=PKG)
    type_password(PW)
    opened()
    draw(60)
    save('into')
    wait(SAVED_INTO, exact=False, pkg=PKG, secs=60)
    now = pull(f)
    check(now.startswith(pdf) and len(now) > len(pdf), 'Recents: opened, marked, saved into the original (%d -> %d B)' % (len(pdf), len(now)))
    kill_app()
    open_with(name, 'Greenline')
    wait(ASKS, pkg=PKG)
    type_password(PW)
    opened()
    time.sleep(6)
    check(red(SHEET) > 200, 'from another app: it asks, opens, and the saved markup is drawn')
    log = sh('logcat -d', check_rc=False, timeout=60)
    check(PW not in log, 'the password is not in the log')
    hits = sh("grep -rlF '%s' /data/data/%s 2>/dev/null || true" % (PW, PKG)).split()
    check(not hits, 'nor anywhere in the app\'s folder %s' % [h.rsplit('/', 1)[-1] for h in hits])
    kill_app()
    open(OUT + '/gl-locked-into.pdf', 'wb').write(now)
    open(OUT + '/gl-locked-copy.pdf', 'wb').write(c)
    # another PDF program reads what we saved
    open_with(name, 'Drive PDF')
    time.sleep(5)
    shot('password-google-asks')
    print('  google: %s' % ' | '.join(t for t, _, p in nodes() if t)[:300], flush=True)
    sh("input text '%s'; input keyevent ENTER" % PW)
    time.sleep(2)
    for t in ('Open', 'OK'):
        if find(t):
            tap(t)
            break
    time.sleep(5)
    shot('password-google-open')
    n = red((0, 280, 1080, 2300))
    check(n > 200, 'Google\'s PDF viewer opens it with the same password and draws the markup (%d red pixels)' % n)
    sh('am force-stop com.google.android.apps.docs; am force-stop com.google.android.documentsui')


def case_steps_desktop():
    print('STEP 21: a sheet marked and measured by the desktop app\'s own code, opened here; a scale change; a copy for the desktop')
    name = 'gl-desktop.pdf'
    data = open(OUT + '/gl-desktop.pdf', 'rb').read()
    sh('pm clear %s; rm -rf %s/Greenline %s/gl-*.pdf' % (PKG, DL, DL))
    adb('push', OUT + '/gl-desktop.pdf', '%s/%s' % (DL, name))
    scan()
    launch()
    open_by_picker(name)
    shot('step21')
    vtap('Markup')
    rs = rows()
    want = ['10.583 m', '24.89 m² · P 21.167 m', 'DESKTOP']
    check(all(any(w in r for r in rs) for w in want) and any('10.583 m' in r and r.endswith('Page 2') for r in rs) and len(rs) == 5, 'step 21: the same markups and numbers: %s' % rs)
    pick_tool('Length', 'Measure')
    set_scale('1:50', 'All sheets')
    time.sleep(2)
    rs = rows()
    check(any('5.292 m' in r and r.endswith('Page 1') for r in rs) and any('5.292 m' in r and r.endswith('Page 2') for r in rs) and any('6.22 m² · P 10.583 m' in r for r in rs), 'scale 1:50 for all sheets renumbers the desktop\'s measurements: %s' % rs)
    tap('Done', pkg=PKG)
    save('copy')
    wait(SAVED_COPY, exact=False, pkg=PKG, secs=60)
    desktop_reads(pull('%s/Greenline/gl-desktop (marked).pdf' % DL), 'step21-back.pdf')
    kill_app()


def case_steps_set():
    print('STEP 24: "All sheets" on the 2,000-page synthetic set (emulator seconds, not a phone\'s)')
    name = 'gl-set.pdf'
    sh('pm clear %s; rm -rf %s/Greenline %s/gl-*.pdf' % (PKG, DL, DL))
    adb('push', REPO + '/corpus/set.pdf', '%s/%s' % (DL, name), timeout=600)
    scan()
    launch()
    open_by_picker(name)
    vtap('Markup')
    pick_tool('Length', 'Measure')
    set_scale('1:100', 'All sheets')
    points([(100, 200), (400, 200)])
    time.sleep(1)
    tap('Done', pkg=PKG)
    vtap('Next page')
    time.sleep(3)
    vtap('Markup')
    pick_tool('Length', 'Measure')
    points([(100, 200), (400, 200)])
    time.sleep(1)
    old = metres(rows())
    tap('Scale 1:100', exact=False, pkg=PKG)
    tap('All sheets', pkg=PKG)
    b = wait('1:50', pkg=PKG)[0]
    SW = (0, 400, 1080, 2100)
    a = adb('exec-out', 'screencap', binary=True)
    sh('input tap %d %d' % ((b[0] + b[2]) // 2, (b[1] + b[3]) // 2))
    t0 = time.time()
    last, changed = None, 0
    while time.time() - t0 < 60:
        s = hashlib.sha256(adb('exec-out', 'screencap', binary=True)).digest()
        if s != last:
            last, changed = s, time.time() - t0
        elif time.time() - t0 - changed > 8:
            break
    new = metres(rows())
    check(len(old) == 2 and len(new) == 2 and all(abs(n - o / 2) < 0.01 for n, o in zip(new, old)), 'step 24: both sheets renumbered %s -> %s' % (old, new))
    print('  (the screen had settled %.1f s after the tap)' % changed)
    kill_app()

CASES = {'install': case_install, 'share': case_share, 'password': case_password, 'into': case_into, 'kill-half': lambda: case_kill('half'), 'kill-whole': lambda: case_kill('whole'),
         'kill-second': lambda: case_kill('second'), 'copy-kill': case_copy_kill, 'changed': case_changed, 'keyboard': case_keyboard,
         'steps-mark': case_steps_mark, 'steps-into': case_steps_into, 'steps-desktop': case_steps_desktop, 'steps-set': case_steps_set}


def selftest():
    a = make_pdf(0.01, 1)
    check(a == make_pdf(0.01, 1) and a != make_pdf(0.01, 2), 'synthetic PDF: repeatable, and different per seed')
    x = int(a.split(b'startxref\n')[1].split(b'\n')[0])
    offs = re.findall(rb'(\d{10}) 00000 n ', a[x:])
    check(len(offs) == 6 and all(a[int(o):].startswith(b'%d 0 obj' % (i + 1)) for i, o in enumerate(offs)), 'its cross-references are right')
    body = 'GLSAVEBACK 1\nfile r-1\nbase 10\nbase_fp 00000000000000ff\nold 3 %s\nnew 8 %s\n' % (sha(b'old'), sha(b'NEWTAIL!'))
    text = body + 'check %s\n' % sha(body.encode())
    m = read_marker(text)
    check(m == dict(base=10, old_len=3, old_sha=sha(b'old'), new_len=8, new_sha=sha(b'NEWTAIL!')), 'marker read')
    check(read_marker(text[:60]) is None and read_marker(text.replace('base 10', 'base 11')) is None, 'a torn or altered marker is not')
    b, t = b'0123456789', b'0123456789NEWTAIL!'
    check(killed_state(b, t, 10, 'half') == b + b'NEWT' and killed_state(b, t, 10, 'whole') == t, 'first save: half / whole of the tail')
    check(killed_state(b + b'oldtail', t, 10, 'half') == b + b'NEWTail', 'second save: half of the new tail over the first one')
    print('KVM usable: %s' % ('yes' if kvm_ready() else 'NO (no case can run)'))


def main(a):
    if a == 'selftest':
        selftest()
    elif a == 'start':
        start()
    elif a == 'stop':
        stop()
    elif a == 'all':
        bad = []
        try:
            start()
            peak = 0
            for n, c in CASES.items():
                # The emulator may use 4 GB at most: near it, start it afresh.
                peak = max(peak, rss_mb())
                if rss_mb() > 3700:
                    print('emulator holds %d MB: restarting it before %s' % (rss_mb(), n), flush=True)
                    stop()
                    start()
                    # Every case clears the app's data first anyway: install the build under test afresh (the
                    # install case brings 0.1.16 itself). See the note at the top.
                    if n != 'install':
                        adb('uninstall', PKG, check_rc=False)
                        adb('install', APK, timeout=600)
                        print('  the build under test installed again after the restart', flush=True)
                release_cache()
                try:
                    SOFT.clear()
                    c()
                    if SOFT:
                        raise Fail('; '.join(SOFT))
                except (Fail, subprocess.SubprocessError) as e:
                    bad.append(n)
                    shot('fail-' + n)
                    print('CASE FAILED %s: %s' % (n, e), flush=True)
                now = rss_mb()  # measured at the end of the case
                peak = max(peak, now)
                print('  emulator holds %d MB after %s%s' % (now, n, ', over 4 GB' if now > 4096 else ''), flush=True)
            print('emulator memory peak seen: %d MB' % peak, flush=True)
        finally:
            stop()
        print('RESULT: %d of %d cases passed%s' % (len(CASES) - len(bad), len(CASES), '; failed: ' + ', '.join(bad) if bad else ''))
        return 1 if bad else 0
    elif a in CASES:
        CASES[a]()
        if SOFT:
            raise Fail('; '.join(SOFT))
    else:
        print(__doc__)
        return 2
    return 0


if __name__ == '__main__':
    try:
        sys.exit(main(sys.argv[1] if len(sys.argv) > 1 else ''))
    except Fail as e:
        print('STOPPED: %s' % e)
        sys.exit(1)
