# SPDX-License-Identifier: MIT
"""Unprivileged, single-window X11 controller. Run with Python -I -S -B."""
import base64
import ctypes as c
import hashlib
import json
import os
import re
import secrets
import socket
import subprocess
import struct
import sys
import time
import zlib

I, U, X, L, P, B = c.c_int, c.c_uint, c.c_ulong, c.c_long, c.c_void_p, c.c_char_p


class Attributes(c.Structure):
    _fields_ = [(k, I) for k in ('x', 'y', 'width', 'height', 'border', 'depth')] + [
        ('visual', P), ('root', X), ('kind', I), ('bitgravity', I), ('gravity', I), ('backing', I),
        ('planes', X), ('pixel', X), ('saveunder', I), ('colormap', X), ('installed', I),
        ('map_state', I), ('all', L), ('mine', L), ('mask', L), ('override', I), ('screen', P)]


class Image(c.Structure):
    _fields_ = [('width', I), ('height', I), ('offset', I), ('fmt', I), ('data', P), ('byte_order', I),
                ('unit', I), ('order', I), ('padding', I), ('depth', I), ('stride', I), ('bpp', I),
                ('red', X), ('green', X), ('blue', X)]


class Client(c.Structure):
    _fields_ = [('client', X), ('mask', U)]


class ClientInfo(c.Structure):
    _fields_ = [('spec', Client), ('length', L), ('value', P)]


def bind(lib, name, result, *args):
    f = getattr(lib, name)
    f.argtypes, f.restype = args, result
    return f


def require(ok):
    if not ok:
        raise ValueError('unsupported or changed window')


def chunk(tag, data):
    return struct.pack('!I', len(data)) + tag + data + struct.pack('!I', zlib.crc32(tag + data))


def encode(image, w, h):
    # Accept the standard local 24/32 bit TrueColor format only. Never expose
    # server-side padding, unused alpha or row tails from the returned XImage.
    require(image.width == w and image.height == h and image.bpp == 32 and image.stride == w * 4 and
            image.byte_order == 0 and image.data and image.fmt == 2 and image.offset == 0 and
            (image.red, image.green, image.blue) in ((0xff0000, 0xff00, 0xff), (0, 0, 0)))
    raw = c.string_at(image.data, w * h * 4)
    rgb = bytearray(w * h * 3)
    for i in range(3):
        rgb[i::3] = raw[2 - i::4]
    rows = b''.join(b'\0' + rgb[i:i + w * 3] for i in range(0, len(rgb), w * 3))
    data = (b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('!IIBBBBB', w, h, 8, 2, 0, 0, 0)) +
            chunk(b'IDAT', zlib.compress(rows, 4)) + chunk(b'IEND', b''))
    require(len(data) <= 3200000)
    return data


class Display:
    def __init__(self):
        require(os.getuid() == os.geteuid() != 0 and re.fullmatch(r':\d{1,4}(?:\.\d{1,2})?', os.getenv('DISPLAY', '')))
        require(not os.getenv('WAYLAND_DISPLAY') and not os.getenv('SSH_CONNECTION') and os.getenv('XDG_SESSION_TYPE', 'x11') == 'x11')
        x, saver, res, test, composite = [c.CDLL('lib' + name) for name in
            ['X11.so.6', 'Xss.so.1', 'XRes.so.1', 'Xtst.so.6', 'Xcomposite.so.1']]
        self.d = d = bind(x, 'XOpenDisplay', P, B)(None)
        require(d)
        # Verify the connected local X server rather than trusting an environment
        # variable alone (for example Xwayland also exports DISPLAY=:0).
        fd = bind(x, 'XConnectionNumber', I, P)(d)
        with socket.fromfd(fd, socket.AF_UNIX, socket.SOCK_STREAM) as client:
            pid, uid, _ = struct.unpack('iII', client.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require(pid > 1 and uid in (0, os.getuid()))
        with open(f'/proc/{pid}/comm', 'rb') as f:
            server = f.read(64).strip()
        require(server in (b'Xorg', b'X', b'Xvfb'))
        self.pad = int(os.environ.get('OPENCOT_PAD', 0))
        if self.pad:
            require(server == b'Xvfb' and pid == int(os.environ['OPENCOT_XVFB']))
        self.atspi = None
        if os.environ.get('DBUS_SESSION_BUS_ADDRESS'):
            try:
                import runpy
                self.atspi = runpy.run_path(os.path.join(os.path.dirname(__file__), 'desktop-atspi.py'))
            except Exception:
                pass
        self.logind = server != b'Xvfb' and os.path.isdir('/run/systemd/seats')
        # A closing window is a routine refusal, not a fatal Xlib exit.
        self.err = False
        self.handler = c.CFUNCTYPE(I, P, P)(self.error)
        bind(x, 'XSetErrorHandler', P, P)(self.handler)
        self.root = bind(x, 'XDefaultRootWindow', X, P)(d)
        self.screen = bind(x, 'XDefaultScreen', I, P)(d)
        self.sync = bind(x, 'XSync', I, P, I)
        self.grab = bind(x, 'XGrabServer', I, P)
        self.ungrab = bind(x, 'XUngrabServer', I, P)
        self.release = bind(x, 'XFree', I, P)
        self.attributes = bind(x, 'XGetWindowAttributes', I, P, X, P)
        self.translate = bind(x, 'XTranslateCoordinates', I, P, X, X, I, I, P, P, P)
        self.query = bind(x, 'XQueryTree', I, P, X, P, P, P, P)
        self.focus = bind(x, 'XGetInputFocus', I, P, P, P)
        self.atom = bind(x, 'XInternAtom', X, P, B, I)
        self.property = bind(x, 'XGetWindowProperty', I, P, X, X, L, L, I, X, P, P, P, P, P)
        self.selection = bind(x, 'XGetSelectionOwner', X, P, X)
        self.pixmap = bind(composite, 'XCompositeNameWindowPixmap', X, P, X)
        self.free_pixmap = bind(x, 'XFreePixmap', I, P, X)
        self.image = bind(x, 'XGetImage', P, P, X, I, I, U, U, X, I)
        self.free_image = bind(x, 'XDestroyImage', I, P)
        self.ids = bind(res, 'XResQueryClientIds', I, P, L, P, P, P)
        self.pid = bind(res, 'XResGetClientPid', I, P)
        self.free_ids = bind(res, 'XResClientIdsDestroy', None, L, P)
        self.saver = bind(saver, 'XScreenSaverQueryInfo', I, P, X, P)
        self.can_test = bind(test, 'XTestQueryExtension', I, P, P, P, P, P)
        self.motion = bind(test, 'XTestFakeMotionEvent', I, P, I, I, I, X)
        self.button = bind(test, 'XTestFakeButtonEvent', I, P, U, I, X)
        self.keyboard = bind(test, 'XTestFakeKeyEvent', I, P, U, I, X)
        self.keycode = bind(x, 'XKeysymToKeycode', c.c_ubyte, P, X)
        self.keysym = bind(x, 'XkbKeycodeToKeysym', X, P, c.c_ubyte, I, I)
        self.keys = bind(x, 'XQueryKeymap', I, P, P)
        self.pointer = bind(x, 'XQueryPointer', I, P, X, P, P, P, P, P, P, P)
        self.receipts = {}
        self.frame = None
        self.state = None
        major, minor = I(), I()
        require(bind(res, 'XResQueryVersion', I, P, P, P)(d, c.byref(major), c.byref(minor)))
        require((major.value, minor.value) >= (1, 2))
        require(self.can_test(d, *[c.byref(I()) for _ in range(4)]))
        self.check()

    def error(self, _d, _event):
        self.err = True
        return 0

    def check(self):
        self.sync(self.d, 0)
        error, self.err = self.err, False
        require(not error)

    def ready(self, grabbed=False):
        # Never block the X server on a session-manager call.
        if self.logind and not grabbed:
            try:
                result = subprocess.run(['/usr/bin/loginctl', 'show-session', 'auto', '--no-pager',
                                         '-p', 'Active', '-p', 'Remote', '-p', 'Type', '-p', 'LockedHint'],
                                        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                                        env={'LC_ALL': 'C'}, timeout=1, check=True)
                if not {b'Active=yes', b'Remote=no', b'Type=x11', b'LockedHint=no'}.issubset(result.stdout.splitlines()):
                    return False
            except (OSError, subprocess.SubprocessError):
                return False
        # MIT-SCREEN-SAVER state must be ScreenSaverOff.
        info = (X * 12)()
        return bool(self.saver(self.d, self.root, info) and I.from_buffer(info, c.sizeof(X)).value == 0)

    def attr(self, wid):
        a = Attributes()
        require(self.attributes(self.d, wid, c.byref(a)) and a.root == self.root and a.map_state == 2)
        return a

    def tree(self, wid):
        root, parent, n, data = X(), X(), U(), c.POINTER(X)()
        require(self.query(self.d, wid, c.byref(root), c.byref(parent), c.byref(data), c.byref(n)))
        try:
            require(n.value <= 4096)
            return parent.value, list(data[:n.value]) if n.value else []
        finally:
            if data:
                self.release(data)

    def prop(self, wid, label):
        atom = self.atom(self.d, label, 1)
        if not atom:
            return None
        kind, fmt, count, left, data = X(), I(), X(), X(), P()
        require(self.property(self.d, wid, atom, 0, 1024, 0, 0, c.byref(kind), c.byref(fmt),
                              c.byref(count), c.byref(left), c.byref(data)) == 0)
        try:
            if not data or left.value:
                return None
            if fmt.value == 8:
                return c.string_at(data, count.value).decode('utf8', 'replace')
            if fmt.value == 32:
                return c.cast(data, c.POINTER(X))[:count.value]
        finally:
            if data:
                self.release(data)

    def identity(self, wid):
        # Require a server-verified local process. A client-supplied PID is
        # neither evidence of ownership nor an authenticated application name.
        result, count = c.POINTER(ClientInfo)(), L()
        self.ids(self.d, 1, c.byref(Client(wid, 2)), c.byref(count), c.byref(result))
        try:
            require(result and count.value == 1)
            pid = self.pid(result)
        finally:
            if result:
                self.free_ids(count, result)
        require(pid > 1)
        path = '/proc/' + str(pid)
        with open(path + '/status', encoding='utf8', errors='replace') as f:
            uid = next(row for row in f if row.startswith('Uid:')).split()[1:]
        require(len(uid) == 4 and all(int(item) == os.getuid() for item in uid))
        app = os.path.basename(os.readlink(path + '/exe'))
        with open(path + '/stat', 'rb') as f:
            start = int(f.read().rsplit(b')', 1)[1].split()[19])
        return pid, app, start

    def position(self, wid):
        x, y, child = I(), I(), X()
        require(self.translate(self.d, wid, self.root, 0, 0, c.byref(x), c.byref(y), c.byref(child)))
        return x.value, y.value

    def in_window(self, wid, child):
        for _ in range(12):
            if child == wid:
                return True
            if child in (0, 1, self.root):
                break
            child, _ = self.tree(child)
        return False

    def record(self, wid):
        require(wid not in (0, 1, self.root))
        a = self.attr(wid)
        require(not a.override and a.kind == 1 and a.depth in (24, 32) and
                40 <= a.width <= 4096 and 40 <= a.height <= 4096 and a.width * a.height <= 8500000)
        pid, app, start = self.identity(wid)
        if self.pad:
            require(pid == self.pad)
            app = 'opencot-pad'
        title = self.prop(wid, b'_NET_WM_NAME') or self.prop(wid, b'WM_NAME')
        require(isinstance(title, str) and title.strip() and len(title) <= 512)
        require(not re.search(r'[\x00-\x1f]|password|credential|screen.?saver|lockscreen|xlock|login|terminal|xterm|konsole|'
                              r'alacritty|kitty|bitwarden|keepass|password|密码|密钥|验证码|终端', title + ' ' + app, re.I))
        focus = X()
        self.focus(self.d, c.byref(focus), c.byref(I()))
        x, y = self.position(wid)
        return dict(id=f'x11-{wid}-{pid}-{start}', pid=pid, app=app, title=title,
                    focused=self.in_window(wid, focus.value), lanes=['visual'],
                    bounds=dict(x=x, y=y, width=a.width, height=a.height))

    def clients(self):
        values = self.prop(self.root, b'_NET_CLIENT_LIST')
        if values is None:
            values = self.tree(self.root)[1]
        require(isinstance(values, list))
        return values[:512]

    def lookup(self, root):
        require(isinstance(root, str) and re.fullmatch(r'x11-\d+-\d+-\d+', root))
        wid = int(root.split('-')[1])
        require(wid in self.clients())
        target = self.record(wid)
        require(target['id'] == root)
        return wid, target

    def unobscured(self, wid, box):
        # On a non-composited server XGetImage on a covered or clipped window
        # has unspecified pixels. Reject any mapped overlap on its ancestor path.
        for _ in range(8):
            parent, _ = self.tree(wid)
            siblings = self.tree(parent)[1]
            require(len(siblings) <= 512)
            px, py = self.position(parent)
            area = self.attr(parent)
            require(px <= box['x'] and py <= box['y'] and
                    px + area.width >= box['x'] + box['width'] and py + area.height >= box['y'] + box['height'])
            for other in siblings[siblings.index(wid) + 1:]:
                a = Attributes()
                require(self.attributes(self.d, other, c.byref(a)))
                if a.map_state != 2:
                    continue
                x, y = px + a.x, py + a.y
                require(x >= box['x'] + box['width'] or y >= box['y'] + box['height'] or
                        x + a.width + 2 * a.border <= box['x'] or y + a.height + 2 * a.border <= box['y'])
            if parent == self.root:
                return
            wid = parent
        raise ValueError()

    def capture(self, wid, target):
        box = target['bounds']
        width, height = box['width'], box['height']
        manager = self.atom(self.d, f'_NET_WM_CM_S{self.screen}'.encode(), 1)
        composited = manager and self.selection(self.d, manager)
        pixmap, image = None, None
        # Freeze stacking only for the bounded image copy. Never wait for the
        # model, a user, a network operation or image compression while grabbed.
        self.grab(self.d)
        try:
            if composited:
                require(not self.attr(wid).border)
                pixmap = self.pixmap(self.d, wid)
                self.check()
                require(pixmap)
            else:
                self.unobscured(wid, box)
            image = self.image(self.d, pixmap or wid, 0, 0, width, height, X(-1), 2)
        finally:
            if pixmap:
                self.free_pixmap(self.d, pixmap)
            self.ungrab(self.d)
            self.sync(self.d, 0)
        try:
            self.check()
            require(image)
            return encode(Image.from_address(image), width, height)
        finally:
            if image:
                self.free_image(image)

    def snapshot(self, root):
        wid, target = self.lookup(root)
        data = self.capture(wid, target)
        require(self.record(wid) == target and self.ready())
        self.check()
        return target, data, hashlib.sha256(data).hexdigest()

    def pointer_state(self, wid):
        x, y, mask, child = I(), I(), U(), X()
        require(self.pointer(self.d, wid, c.byref(X()), c.byref(child), c.byref(I()), c.byref(I()),
                             c.byref(x), c.byref(y), c.byref(mask)))
        # NumLock and CapsLock are harmless for the small set of navigation keys.
        require(not (mask.value & ~(2 | 16)))
        return child.value, x.value, y.value

    def dispatch(self, target, action):
        root = target['id']
        box = target['bounds']
        key, button, amount = None, None, 1
        kind, dest = action['action'], action['target']
        if kind == 'key_press':
            require(dest == {'focused': True})
            sym = {'enter': 0xff0d, 'tab': 0xff09, 'esc': 0xff1b, 'backspace': 0xff08, 'left': 0xff51,
                   'up': 0xff52, 'right': 0xff53, 'down': 0xff54, 'home': 0xff50, 'end': 0xff57, 'space': 0x20}[action['key']]
            key = self.keycode(self.d, sym)
            require(key and self.keysym(self.d, key, 0, 0) == sym)
        elif kind in ('click', 'scroll'):
            point = dest['point']
            x, y = point['x'], point['y']
            require(point['space'] == 'capture_px' and type(x) is int and type(y) is int and
                    0 <= x < box['width'] and 0 <= y < box['height'])
            if kind == 'click':
                require(action['button'] == 'left' and action['count'] == 1)
                button = 1
            else:
                amount = action['amount']
                require(type(amount) is int and 1 <= amount <= 10)
                button = {'up': 4, 'down': 5, 'left': 6, 'right': 7}[action['direction']]
        else:
            return False
        wid, live = self.lookup(root)
        require(live == target and live['focused'] and self.ready())
        self.grab(self.d)
        started = False
        try:
            self.unobscured(wid, box)
            require(self.position(wid) == (box['x'], box['y']))
            focus = X()
            self.focus(self.d, c.byref(focus), c.byref(I()))
            require(self.in_window(wid, focus.value) and self.ready(grabbed=True))
            keys = c.create_string_buffer(32)
            self.keys(self.d, keys)
            require(not any(keys.raw))
            self.pointer_state(wid)
            self.check()
            if key:
                started = True
                self.keyboard(self.d, key, 1, 0)
                self.keyboard(self.d, key, 0, 0)
            else:
                require(self.motion(self.d, self.screen, box['x'] + x, box['y'] + y, 0))
                self.check()
                top, _, _ = self.pointer_state(self.root)
                require(self.in_window(top, wid) and self.pointer_state(wid)[1:] == (x, y))
                started = True
                for _ in range(amount):
                    self.button(self.d, button, 1, 0)
                    self.button(self.d, button, 0, 0)
            self.check()
        except Exception:
            if started:
                raise RuntimeError('unconfirmed dispatch')
            raise
        finally:
            self.ungrab(self.d)
            self.sync(self.d, 0)
        return True

    def handle(self, req):
        op = req['op']
        if op == 'health':
            return dict(ready=self.ready())
        require(self.ready())
        if op == 'windows':
            windows = []
            screen = self.attr(self.root)
            for wid in self.clients():
                try:
                    item = self.record(wid)
                    self.check()
                    if 'pid' not in req or item['pid'] == req['pid']:
                        if self.atspi and item['focused']:
                            try:
                                self.atspi['inspect_controls'](item)
                                item['lanes'].append('semantic')
                            except Exception:
                                pass
                        windows.append(item)
                    if len(windows) == 128:
                        break
                except Exception:
                    self.err = False
            return dict(windows=windows, displays=[dict(primary=True, bounds=dict(width=screen.width, height=screen.height))])
        if op == 'observe':
            self.state = None
            require(req['lane'] in ('visual', 'semantic'))
            target, data, sha = self.snapshot(req['root'])
            self.state = secrets.token_hex(24)
            semantic = self.atspi['inspect_controls'](target) if req['lane'] == 'semantic' else None
            self.frame = (target, sha, time.monotonic() + 120, semantic)
            if semantic:
                digest = hashlib.sha256(json.dumps(semantic[0], sort_keys=True).encode()).hexdigest()
                return dict(root=req['root'], state=self.state, lane='semantic', sha256=digest, controls=semantic[0])
            return dict(root=req['root'], state=self.state, lane='visual', sha256=sha,
                        width=target['bounds']['width'], height=target['bounds']['height'],
                        png=base64.b64encode(data).decode('ascii'), capabilities=['click', 'scroll', 'key'])
        if op == 'act':
            key, action, state = req['key'], req['action'], req['state']
            require(isinstance(key, str) and 8 <= len(key) <= 80)
            fp = hashlib.sha256(json.dumps([action, state], sort_keys=True).encode()).digest()
            if key in self.receipts:
                old, status = self.receipts[key]
                return dict(status=status if old == fp else 'refused')
            if not state or self.state != state or len(self.receipts) >= 1024:
                return dict(status='refused')
            self.state = None
            target, sha, expires, semantic = self.frame
            status = 'refused'
            try:
                require(expires > time.monotonic() and target['focused'])
                current, _, digest = self.snapshot(target['id'])
                require(target == current and digest == sha)
                if semantic:
                    def verify():
                        require(self.lookup(target['id'])[1] == target and self.ready())
                    if self.atspi['perform'](target, semantic, action, verify):
                        status = 'dispatched'
                elif self.dispatch(target, action):
                    status = 'dispatched'
            except (ValueError, TypeError, KeyError, OSError):
                self.err = False
            self.receipts[key] = (fp, status)
            return dict(status=status)
        raise ValueError()


def main():
    try:
        display = Display()
    except Exception:
        display = None
    while True:
        line = sys.stdin.buffer.readline(65537)
        if not line.endswith(b'\n') or len(line) > 65536:
            return
        req = json.loads(line)
        try:
            if not display and req['op'] == 'health':
                result = {'ready': False}
            else:
                result = display.handle(req)
            row = dict(id=req['id'], ok=True, data=result)
        except Exception:
            row = dict(id=req['id'], ok=False)
        print(json.dumps(row, separators=(',', ':')), flush=True)


if __name__ == '__main__':
    main()
