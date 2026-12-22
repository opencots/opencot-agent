# SPDX-License-Identifier: MIT
"""Opt-in Xvfb fixture. Refuse to touch an existing desktop."""
import base64
import ctypes as c
import hashlib
import json
import os
import pathlib
import runpy
import subprocess
import sys

assert os.environ.get('OPENCOT_X11_FIXTURE') == '1'
auth = pathlib.Path(os.environ['XAUTHORITY'])
assert auth.parent.name.startswith('xvfb-run.') and auth.stat().st_uid == os.getuid()
library = runpy.run_path(sys.argv[1])
display = library['Display']()
d, root, bind = display.d, display.root, library['bind']
assert display.clients() == [] and display.ready()
lib = c.CDLL('libX11.so.6')
I, U, X, P, B = c.c_int, c.c_uint, c.c_ulong, c.c_void_p, c.c_char_p
create = bind(lib, 'XCreateSimpleWindow', X, P, X, I, I, U, U, U, X, X)
name = bind(lib, 'XStoreName', I, P, X, B)
show = bind(lib, 'XMapRaised', I, P, X)
focus = bind(lib, 'XSetInputFocus', I, P, X, I, X)
destroy = bind(lib, 'XDestroyWindow', I, P, X)
select = bind(lib, 'XSelectInput', I, P, X, c.c_long)
next_event = bind(lib, 'XNextEvent', I, P, P)
pending = bind(lib, 'XPending', I, P)
color = bind(lib, 'XSetWindowBackground', I, P, X, X)
clear = bind(lib, 'XClearWindow', I, P, X)


def window(title, offset):
    wid = create(d, root, offset, 125, 315, 235, 0, 0, 0xadddee)
    name(d, wid, title)
    select(d, wid, 1 | 2 | 4 | 8)
    show(d, wid)
    focus(d, wid, 2, 0)
    display.check()
    return wid


def events():
    raw = (X * 24)()
    display.check()
    sequence = []
    while pending(d):
        next_event(d, raw)
        sequence.append(I.from_buffer(raw).value)
    return sequence


main = window(b'OpenCoT temporary text pad', 80)
with subprocess.Popen(['/usr/bin/python3', '-I', '-S', '-B', sys.argv[1]],
                      stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as proc:
    def call(op, ok=True, **kw):
        print(json.dumps(dict(id=123, op=op, **kw)), file=proc.stdin, flush=True)
        msg = json.loads(proc.stdout.readline())
        assert msg['id'] == 123 and msg['ok'] == ok, (op, msg.get('ok'))
        return msg.get('data')

    assert call('health')['ready']
    windows = call('windows')['windows']
    assert len(windows) == 1, windows
    first = windows[0]
    assert first['pid'] == os.getpid() and first['focused'] and first['lanes'] == ['visual']
    assert not call('windows', pid=1)['windows']

    def observe():
        view = call('observe', root=first['id'], lane='visual')
        data = base64.b64decode(view['png'])
        assert data[:8] == b'\x89PNG\r\n\x1a\n' and view['sha256'] == hashlib.sha256(data).hexdigest()
        assert (view['width'], view['height']) == (315, 235)
        return view['state']

    point = dict(point=dict(space='capture_px', x=42, y=88))
    click = dict(action='click', button='left', count=1, target=point)

    def act(key, state, action):
        return call('act', state=state, key=key, action=action)['status']

    call('observe', ok=False, root=first['id'], lane='semantic')
    state = observe()
    assert act('badpoint', state, dict(click, target=dict(point=dict(space='capture_px', x=410, y=88)))) == 'refused'
    assert events() == []
    state = observe()
    assert act('click001', state, click) == 'dispatched'
    assert act('click001', state, click) == 'dispatched'
    assert act('click001', state, dict(click, count=2)) == 'refused'
    assert act('click002', state, click) == 'refused'
    assert events() == [4, 5]
    assert act('scroll01', observe(), dict(action='scroll', amount=2, direction='up', target=point)) == 'dispatched'
    assert events() == [4, 5, 4, 5]
    assert act('keypress', observe(), dict(action='key_press', key='tab', target=dict(focused=True))) == 'dispatched'
    assert events() == [2, 3]
    state = observe()
    other = window(b'Temporary protected password manager', 550)
    assert act('redirect', state, click) == 'refused'
    assert len(call('windows')['windows']) == 1
    focus(d, main, 2, 0)
    display.check()
    state = observe()
    cover = window(b'Overlap', 94)
    focus(d, main, 2, 0)
    display.check()
    assert act('occluded', state, click) == 'refused'
    call('observe', ok=False, root=first['id'], lane='visual')
    destroy(d, cover)
    display.check()
    state = observe()
    color(d, main, 0xaabb07)
    clear(d, main)
    display.check()
    assert act('contents', state, click) == 'refused'
    assert events() == []
    destroy(d, main)
    destroy(d, other)
    display.check()
    assert not call('windows')['windows']
    proc.stdin.close()
    assert proc.wait(timeout=3) == 0
