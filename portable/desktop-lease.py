# SPDX-License-Identifier: MIT
"""Bounded private X11 session. Only the bundled workspace may be started."""
import os
import secrets
import select
import signal
import struct
import subprocess
import sys
import tempfile
import time

PY = ['/usr/bin/python3', '-I', '-S', '-B']


def pad():
    sys.path.append('/usr/lib/python3/dist-packages')
    import gi
    gi.require_version('Gtk', '3.0')
    from gi.repository import Gtk, Gdk, GLib
    Gtk.Settings.get_default().set_property('gtk-cursor-blink', False)
    Gtk.Settings.get_default().set_property('gtk-enable-animations', False)
    window = Gtk.Window(title='OpenCoT Pad')
    window.set_default_size(640, 320)
    window.set_border_width(20)
    window.set_position(Gtk.WindowPosition.CENTER)
    area = Gtk.Box(orientation=Gtk.Orientation.VERTICAL, spacing=12)
    window.add(area)
    entry = Gtk.Entry()
    entry.get_accessible().set_name('Note')
    entry.set_max_length(1000)
    button = Gtk.Button(label='Apply')
    label = Gtk.Label(label='Ready')
    label.set_line_wrap(True)
    button.connect('clicked', lambda _: label.set_text(entry.get_text()))
    for widget in (entry, button, label):
        area.pack_start(widget, False, False, 0)
    window.connect('destroy', Gtk.main_quit)
    window.show_all()
    window.get_window().focus(Gdk.CURRENT_TIME)
    entry.grab_focus()
    # Let GTK finish the initial configure/focus and AT-SPI registration.
    GLib.timeout_add(250, lambda: print('ready', flush=True))
    Gtk.main()


def field(data):
    return struct.pack('!H', len(data)) + data


def lease():
    os.umask(0o077)
    processes = []

    # Keep each leader unreaped until the whole group has been retired.
    # This prevents reuse of its numeric process group during cleanup.
    def alive(proc):
        flags = os.WEXITED | os.WNOHANG | os.WNOWAIT
        return os.waitid(os.P_PID, proc.pid, flags) is None

    expires = time.monotonic() + 900

    def spawn(args, **kwargs):
        proc = subprocess.Popen(args, env=env, cwd=home, start_new_session=True,
                                stderr=subprocess.DEVNULL, **kwargs)
        processes.append(proc)
        return proc

    # Cold GTK/AT-SPI startup competes with other desktop probes. Leave
    # time for the controller to reply before its first 21 s RPC expires.
    startup = time.monotonic() + 15

    def ready(args):
        proc = spawn(args, stdout=subprocess.PIPE, stdin=subprocess.DEVNULL)
        remaining = min(8, startup - time.monotonic())
        if remaining <= 0 or not select.select([proc.stdout], [], [], remaining)[0]:
            raise TimeoutError()
        return proc, proc.stdout.readline(512).strip()

    def shutdown(*_):
        raise SystemExit()

    signal.signal(signal.SIGTERM, shutdown)
    signal.signal(signal.SIGINT, shutdown)
    with tempfile.TemporaryDirectory(prefix='opencot-display-', dir='/tmp') as home:
        auth = os.path.join(home, 'authority')
        env = dict(PATH='/usr/bin:/bin', HOME=home, XDG_RUNTIME_DIR=home, TMPDIR=home,
                   LANG='C.UTF-8', XAUTHORITY=auth, GDK_BACKEND='x11', NO_AT_BRIDGE='0')
        with open(auth, 'xb') as out:
            out.write(b'\xff\xff' + field(b'') + field(b'') +
                      field(b'MIT-MAGIC-COOKIE-1') + field(secrets.token_bytes(16)))
        try:
            server, num = ready(['/usr/bin/Xvfb', '-displayfd', '1', '-auth', auth,
                                 '-screen', '0', '1024x768x24', '-nolisten', 'tcp', '-noreset'])
            if not num.isdigit():
                return
            env['DISPLAY'] = ':' + num.decode('ascii')
            addr = 'unix:path=' + home + '/session'
            _, address = ready(['/usr/bin/dbus-daemon', '--session', '--nofork',
                                '--print-address=1', '--address=' + addr])
            if not address.startswith(addr.encode()):
                return
            env['DBUS_SESSION_BUS_ADDRESS'] = addr
            workspace, line = ready(PY + [__file__, 'pad'])
            if line != b'ready':
                return
            env.update(OPENCOT_PAD=str(workspace.pid), OPENCOT_XVFB=str(server.pid))
            controller = spawn(PY + [os.path.join(os.path.dirname(__file__), 'desktop-x11.py')],
                               stdin=subprocess.PIPE)
            # The outer pipe belongs solely to the broker. EOF (including
            # an abrupt broker exit) must retire all private processes.
            fd = controller.stdin.fileno()
            os.set_blocking(fd, False)
            pending = bytearray()
            while time.monotonic() < expires and all(alive(p) for p in processes):
                incoming, writable, _ = select.select([0], [fd] if pending else [], [], .25)
                if incoming:
                    chunk = os.read(0, 65536)
                    if not chunk or len(pending) + len(chunk) > 8 * 65536:
                        break
                    pending.extend(chunk)
                if writable:
                    del pending[:os.write(fd, pending)]
        finally:
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
            for sig in (signal.SIGTERM, signal.SIGKILL):
                for proc in reversed(processes):
                    try:
                        os.killpg(proc.pid, sig)
                    except ProcessLookupError:
                        pass
                if sig == signal.SIGTERM:
                    time.sleep(.2)
            for proc in reversed(processes):
                proc.wait(timeout=1)


if __name__ == '__main__':
    pad() if sys.argv[1:] == ['pad'] else lease()
