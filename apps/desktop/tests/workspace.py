"""Several real terminals in one workspace window, on its own Xvfb server, on a Mac
(`mac.py`) or on Windows (`win.py`).

`daily` covers keys, hidden output, reopening and End. `faults` covers a Host that dies under
an open window, mouse use, the project filter, many sessions and sustained output. `remote`
covers two Hosts of other accounts behind a fake `ssh` that only changes accounts."""
import argparse
import contextlib
import ctypes
import os
from pathlib import Path
import select
import shutil
import signal
import socket
import struct
import subprocess as sp
import sys
import tempfile
import threading
import time
import zlib

from endpoint import WINDOWS, installed, own_environment
from pair import display_number, state_of, stop, wait_for


def png(framebuffer, target):
    """Save Xvfb's own 24-bit XWD framebuffer without an image tool."""
    data = framebuffer.read_bytes()
    head = struct.unpack('>25I', data[:100])
    size, width, height, stride, colors = head[0], head[4], head[5], head[12], head[19]
    pixels = data[size + colors * 12:]
    rows = bytearray()
    for y in range(height):
        line = pixels[y * stride:y * stride + width * 4]
        row = bytearray(width * 3)
        row[0::3], row[1::3], row[2::3] = line[2::4], line[1::4], line[0::4]
        rows += b'\0' + row

    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))
    target.write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>2I5B', width, height, 8, 2, 0, 0, 0))
                       + chunk(b'IDAT', zlib.compress(bytes(rows))) + chunk(b'IEND', b''))

MAC = sys.platform == 'darwin'
LINUX = not MAC and not WINDOWS
if WINDOWS:
    import win
# The commands of the tests are for this shell.
SHELL = win.BASH if WINDOWS else '/bin/sh'
READ_ONLY = 0o444 if WINDOWS else 0o400
WINDOW, HOST = ('ottiri.exe', 'ottirid.exe') if WINDOWS else ('ottiri', 'ottirid')


def keys_for(seconds):
    """Shell: write down every key that comes in this time."""
    return f'stty raw -echo; timeout {seconds} cat' if WINDOWS else f'stty raw -echo min 0 time {seconds}0; cat'


# The bar beside the terminal, in a window of 1440 x 900.
CHANGES, FILES, ARTIFACTS, OPTIONS, ACCESS = ((1416, y) for y in (96, 138, 180, 222, 264))


class Desk:
    """One window, its own Host and its own display. Everything lives below `tmp`."""

    def __init__(self, tmp, viewer, daemon, shots):
        home, runtime, self.screen, pair = (tmp/name for name in ('home', 'runtime', 'screen', 'pair'))
        self.tmp, self.shots, self.window, self.hosts = tmp, shots, None, []
        for path in (home, runtime, self.screen, pair):
            path.mkdir(mode=0o700)
        shutil.copy2(viewer, pair/viewer.name)
        self.daemon = pair/installed(daemon, pair).name
        self.env = own_environment(home) | {'SHELL': SHELL, 'LANG': 'C.UTF-8', 'OTTIRI_LOCAL_RELAY': '1'}
        if not WINDOWS:
            self.env['XDG_RUNTIME_DIR'] = str(runtime)
        self.profile = tmp/'profile'
        self.command = [str(pair/viewer.name), '--profile', str(self.profile)]
        self.start_display()

    def start_display(self):
        read, write = os.pipe()
        self.display_log = self.tmp/'display.log'
        self.xvfb = sp.Popen(['Xvfb', '-displayfd', str(write), '-noreset', '-screen', '0', '1440x900x24', '-fbdir',
                              str(self.screen), '-nolisten', 'tcp'], pass_fds=[write],
                             stderr=self.display_log.open('wb'))
        os.close(write)
        self.env['DISPLAY'] = ':' + display_number(read)
        os.close(read)

    def close(self):
        if self.xvfb.poll() is not None:
            print('Xvfb ended early:', self.xvfb.returncode, self.display_log.read_text(errors='replace')[-2000:])
        stop(self.window)
        # The window may have started a Host that the test never asked for.
        with contextlib.suppress(OSError, ValueError, IndexError, AssertionError):
            self.host_pid()
        for number, wait in ((signal.SIGTERM, 3), (signal.SIGKILL, 3)):
            for host in self.hosts:
                with contextlib.suppress(ProcessLookupError):
                    signal.pidfd_send_signal(host, number)
            for host in self.hosts:
                select.select([host], [], [], wait)
        for host in self.hosts:
            os.close(host)
        stop(self.xvfb)

    def host_pid(self):
        """The Host of this profile. It is remembered so that close() stops it."""
        pid = int((state_of(self.profile/'home')/'run/daemon.endpoint').read_bytes().splitlines()[0])
        assert Path(f'/proc/{pid}/exe').samefile(self.daemon)
        self.watch(pid)
        return pid

    def watch(self, pid):
        """close() ends this process."""
        self.hosts.append(os.pidfd_open(pid))

    def signal_host(self, number):
        self.host_pid()
        signal.pidfd_send_signal(self.hosts[-1], number)

    def own_clipboard(self):
        """Before a click that copies: on Windows the clipboard is one for all tests."""

    def copied(self):
        """The text in the clipboard."""
        return sp.run(['xclip', '-selection', 'clipboard', '-o'], env=self.env, timeout=5, capture_output=True).stdout

    def copy(self, text):
        sp.run(['xclip', '-selection', 'clipboard', '-i'], input=text, env=self.env, check=True, timeout=5)

    def host_ended(self, wait):
        return bool(select.select([self.hosts[-1]], [], [], wait)[0])

    def new_shell(self, folder):
        """A session that another program starts. Its own window finds no display."""
        sp.run(self.command + ['new', str(folder), SHELL], env=self.env | {'DISPLAY': ''}, timeout=20,
               stdout=sp.DEVNULL, stderr=sp.DEVNULL)

    def selected(self):
        """What the mouse selected, for the middle button."""
        return sp.run(['xclip', '-selection', 'primary', '-o'], env=self.env, timeout=5, capture_output=True).stdout

    def copy_picture(self, file, kind='image/png'):
        sp.run(['xclip', '-selection', 'clipboard', '-t', kind, '-i', str(file)], env=self.env, check=True,
               timeout=5, stdout=sp.DEVNULL, stderr=sp.DEVNULL)

    def xd(self, *args):
        return sp.check_output(['xdotool', *map(str, args)], env=self.env, text=True, timeout=15).strip()

    def listing(self):
        lines = sp.check_output(self.command + ['list'], env=self.env, timeout=10, text=True).splitlines()
        return [line.split('\t')[0] for line in lines]

    def windows(self):
        found = sp.run(['xdotool', 'search', '--onlyvisible', '--name', 'Ottiri'], env=self.env, text=True,
                       capture_output=True, timeout=10)
        return found.stdout.split()

    def open(self):
        self.window = sp.Popen(self.command, env=self.env, cwd=self.tmp)
        win = wait_for(self.windows, 'workspace window', self.window)[0]
        self.host_pid()
        # Docks and window lists find the entry in the app menu by this name.
        assert '"ottiri"' in sp.check_output(['xprop', '-id', win, 'WM_CLASS'], env=self.env, text=True)
        self.xd('windowsize', '--sync', win, 1440, 900)
        self.xd('windowfocus', '--sync', win)
        time.sleep(.4)

    def quit(self):
        """Close the window as its close button does, and wait for its end."""
        self.ask_to_close()
        self.window.wait(10)

    def ask_to_close(self):
        """What a window manager sends. There is none here, and not every `xdotool` can do it."""
        x11 = ctypes.CDLL('libX11.so.6')
        x11.XOpenDisplay.restype, x11.XInternAtom.restype = ctypes.c_void_p, ctypes.c_ulong
        screen = ctypes.c_void_p(x11.XOpenDisplay(self.env['DISPLAY'].encode()))
        assert screen, 'no display'
        window, = self.windows()
        protocols, close = (x11.XInternAtom(screen, name, False) for name in (b'WM_PROTOCOLS', b'WM_DELETE_WINDOW'))
        # XClientMessageEvent: type, serial, send_event, display, window, message_type, format, data.
        event = (ctypes.c_long * 24)(33, 0, 1, screen.value, int(window), protocols, 32, close)
        assert x11.XSendEvent(screen, ctypes.c_ulong(int(window)), False, ctypes.c_long(0), event)
        x11.XCloseDisplay(screen)

    def submit(self, text):
        self.xd('type', '--delay', 8, '--', text)
        self.xd('key', 'Return')

    def click(self, x, y):
        self.xd('mousemove', x, y, 'sleep', '.05', 'click', 1)
        time.sleep(.3)

    def rename(self, name):
        """The session on the screen, by its title."""
        self.xd('mousemove', 400, 88, 'click', '--repeat', 2, '--delay', 60, 1, 'sleep', '.4', 'key', 'ctrl+a')
        self.xd('type', '--delay', 8, '--', name)
        self.xd('key', 'Return')

    def showing(self):
        """Whether there is something to take a picture of."""
        return self.xvfb.poll() is None

    def shot(self, name):
        if self.shots:
            time.sleep(.4)
            png(self.screen/'Xvfb_screen0', self.shots/f'{name}.png')

    def ink(self, x, y, width, height):
        """How many bright pixels an area of the window has."""
        data = (self.screen/'Xvfb_screen0').read_bytes()
        head = struct.unpack('>25I', data[:100])
        start = head[0] + head[19] * 12
        line = lambda at: data[start + at * head[12] + x * 4:start + at * head[12] + (x + width) * 4]
        return sum(value > 150 for at in range(y, y + height) for value in line(at)[1::4])

    def holds(self, text, window=None):
        """Whether a text is in the memory of a window: this one, or another one of the profile."""
        pid = (window or self.window).pid
        with open(f'/proc/{pid}/maps') as maps, open(f'/proc/{pid}/mem', 'rb', 0) as memory:
            for line in maps:
                span, rights = line.split()[:2]
                if rights.startswith('rw') and '[v' not in line:
                    first, last = (int(part, 16) for part in span.split('-'))
                    with contextlib.suppress(OSError, ValueError, OverflowError):
                        memory.seek(first)
                        if text.encode() in memory.read(last - first):
                            return True
        return False

    def says(self, text, window=None):
        """Wait for a text that this window has not shown before, in its memory."""
        wait_for(lambda: self.holds(text, window), f'"{text}" in the window', self.window)

    def create(self, project):
        before = len(self.listing())
        self.xd('key', 'ctrl+shift+t')
        time.sleep(.3)
        self.xd('key', 'ctrl+a')
        self.xd('type', '--delay', 8, '--', project)
        # Folder, Claude, Codex, Pi, Shell. The window remembers the last choice.
        self.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab', 'space')
        if before == 0:
            self.shot('new-session')
        self.xd('key', 'Return')
        wait_for(lambda: len(self.listing()) == before + 1, 'new session', self.window)
        time.sleep(2 if WINDOWS else .5)  # Git Bash mixes up what is typed before it is ready.

    def create_on(self, back, folder):
        """Choose the Host `back` Tab stops before the folder, then type the project."""
        self.xd('key', 'ctrl+shift+t')
        time.sleep(.4)
        self.xd('key', *['shift+Tab'] * back, 'space', 'sleep', '.2')
        self.xd('key', 'ctrl+a')
        self.xd('type', '--delay', 8, '--', folder)
        self.xd('key', 'Tab', 'Tab', 'Tab', 'Tab', 'Tab', 'space')
        self.shot('new-on-host')
        self.xd('key', 'Return')
        time.sleep(1.5)
        where, pid = self.shell()
        assert where == folder, f'{where} instead of {folder}'
        return pid

    def ready(self):
        """Git Bash can lose the first letter after its size has changed or Ctrl+C. This one may be lost."""
        if WINDOWS:
            self.xd('type', ' ')
            time.sleep(.4)

    def shell(self):
        """(folder, PID) of the shell that receives what is typed now."""
        receipt = self.tmp/'receipt'
        self.ready()
        self.submit(f'echo {HERE} > {receipt}.tmp; mv {receipt}.tmp {receipt}')

        def told():
            with contextlib.suppress(FileNotFoundError, PermissionError): # Windows: it is being renamed
                return receipt.read_text().split()
        folder, pid = wait_for(told, 'shell in the visible terminal', self.window)
        receipt.unlink()
        return type(self.tmp)(folder), int(pid)


class MacDesk(Desk):
    def __init__(self, tmp, viewer, daemon, shots):
        # The longest name of a socket has 103 bytes there, and /tmp is a link.
        super().__init__(tmp.resolve(), viewer, daemon, shots)

    def start_display(self):
        import mac
        self.mac, self.display = mac, mac.Screen(self.tmp)
        self.env |= {'LANG': 'en_US.UTF-8'} | self.display.env()

    def close(self):
        stop(self.window)
        with contextlib.suppress(OSError, ValueError, IndexError, AssertionError):
            self.host_pid()
        for number, wait in ((signal.SIGTERM, 3), (signal.SIGKILL, 3)):
            for host in self.hosts:
                if not host.ended(0.01):
                    host.send(number)
                    host.ended(wait)

    def host_pid(self):
        pid = int((state_of(self.profile/'home')/'run/daemon.endpoint').read_bytes().splitlines()[0])
        assert program(pid).samefile(self.daemon)
        self.watch(pid)
        return pid

    def watch(self, pid):
        self.hosts.append(self.mac.Handle(pid))

    def window_of(self, program):
        """The process of a window that another program opened. Only on Windows."""
        for pid in win.everything():
            with contextlib.suppress(OSError):
                if (found := win.Handle(pid)).program() == Path(program):
                    self.display.openers.append(win.Opener(pid))
                    return found

    def signal_host(self, number):
        self.host_pid()
        self.hosts[-1].send(number)

    def host_ended(self, wait):
        return self.hosts[-1].ended(wait)

    def showing(self):
        return self.window and self.window.poll() is None

    def new_shell(self, folder):
        before = len(self.listing())
        other = sp.Popen(self.command + ['new', str(folder), SHELL], env=self.env, stdout=sp.DEVNULL, stderr=sp.DEVNULL)
        wait_for(lambda: len(self.listing()) > before, 'the new session', other)
        stop(other)

    def copied(self):
        return self.display.copied()

    def copy(self, text):
        self.display.copy(text)

    def copy_picture(self, file, kind='image/png'):
        self.display.copy(file.read_bytes(), {'image/png': 'public.png', 'image/jpeg': 'public.jpeg'}[kind])

    def xd(self, *args):
        return self.display.xd(*args)

    def windows(self):
        return self.display.windows()

    def open(self):
        self.window = sp.Popen(self.command, env=self.env, cwd=self.tmp)
        win = str(self.window.pid)
        wait_for(lambda: win in self.windows(), 'workspace window', self.window)
        self.host_pid()
        self.xd('windowsize', win, 1440, 900, 'windowfocus', win)
        time.sleep(.4)

    def shot(self, name):
        if self.shots:
            time.sleep(.4)
            self.display.shot(self.shots/f'{name}.png')

    def ink(self, x, y, width, height):
        return self.display.ink(x, y, width, height)

    def ask_to_close(self):
        self.display.ask_to_close()

    def holds(self, text, window=None):
        """Without a window it is the one that has the keyboard."""
        return self.display.holds(text, window and window.pid)


class WinDesk(MacDesk):
    def __init__(self, tmp, viewer, daemon, shots):
        super().__init__(win.ShellPath(tmp), viewer, daemon, shots)

    def start_display(self):
        self.mac, self.display = win, win.Screen()

    def own_clipboard(self):
        self.display.clipboard.take()

    def copy_picture(self, file, kind='image/png'):
        self.display.copy(file.read_bytes(), kind)

    def open(self):
        before = self.windows()
        self.window = sp.Popen(self.command, env=self.env, cwd=self.tmp)
        new = lambda: [it for it in self.windows() if it not in before]
        window, = wait_for(new, 'workspace window', self.window)
        self.display.openers.append(win.Opener(self.window.pid))
        self.host_pid()
        self.xd('windowsize', window, 1440, 900, 'windowfocus', window)
        time.sleep(.4)


if MAC:
    Desk = MacDesk
elif WINDOWS:
    Desk = WinDesk


# The folder and the PID of a shell, as its computer knows them.
HERE = '$(pwd -W) $(cat /proc/$$/winpid)' if WINDOWS else '$PWD $$'


def folders(tmp, *names):
    for name in names:
        (tmp/name).mkdir(mode=0o700)
    return [tmp/name for name in names]


def repositories(tmp, *names, remote=None):
    """Folders that Ottiri suggests a Project for, all with the same `remote` if there is one."""
    made = folders(tmp, *names)
    for folder in made:
        sp.run(['git', 'init', '-q', str(folder)], check=True)
        if remote:
            sp.run(['git', '-C', str(folder), 'remote', 'add', 'origin', remote], check=True)
    return made


def late_paste(desk, first, second, a, b):
    """The clipboard answers only after another session was opened: neither gets the text."""
    late = desk.tmp/'late'
    late.write_bytes(b'touch late')
    owner = sp.Popen(['xclip', '-quiet', '-selection', 'clipboard', '-i', str(late)], env=desk.env, stderr=sp.DEVNULL)
    wait_for(lambda: desk.copied() == b'touch late', 'the slow clipboard', desk.window)
    owner.send_signal(signal.SIGSTOP)
    desk.xd('key', 'ctrl+v', 'Return', 'sleep', '.3', 'key', 'ctrl+Page_Down', 'sleep', '.3')
    owner.send_signal(signal.SIGCONT)
    time.sleep(1)
    assert desk.shell() == a
    desk.xd('key', 'ctrl+Page_Up', 'sleep', '.3')
    assert desk.shell() == b
    assert not (first/'late').exists() and not (second/'late').exists()
    stop(owner)
    print('PASS: a paste that comes late goes to no other session')


def daily(desk):
    first, second = folders(desk.tmp, 'riverbank', 'beacon')
    desk.open()
    desk.shot('empty')
    desk.create(first)
    a = desk.shell()
    desk.create(second)
    b = desk.shell()
    assert (a[0], b[0]) == (first, second) and a[1] != b[1]
    assert len(desk.windows()) == 1, 'a terminal opened its own window'
    print('PASS: two projects, two shells, one window')

    # Leave output running in a hidden terminal, then come back to it.
    desk.submit('i=0; while [ $i -lt 20000 ]; do i=$((i+1)); echo "line $i"; done; touch burst')
    desk.xd('key', 'ctrl+Page_Down')
    assert desk.shell() == a
    wait_for((second/'burst').exists, 'hidden output', desk.window)
    desk.submit('echo visible again')
    desk.shot('first')
    desk.xd('key', 'ctrl+Page_Up')
    assert desk.shell() == b
    desk.submit('stty size > size')
    wait_for(lambda: (second/'size').exists() and (second/'size').read_text(), 'PTY size', desk.window)
    rows, cols = map(int, (second/'size').read_text().split())
    assert rows > 30 and cols > 90, f'the PTY does not fill the pane: {cols}x{rows}'
    desk.shot('second')
    print(f'PASS: hidden output, switching both ways, {cols}x{rows} cells')

    desk.submit('clear; echo copied-from-pane')
    # Typed by a machine, its Enter may wait for a moment.
    time.sleep(.8)
    # First cell of the pane: right of the sidebar, below its bar.
    desk.xd('mousemove', 350, 127, 'mousedown', 1, 'mousemove', 420, 127, 'mousemove', 492, 127, 'mouseup', 1)
    desk.xd('key', 'ctrl+c')
    assert desk.copied() == b'copied-from-pane', desk.copied()
    desk.copy(b'touch pasted')
    desk.xd('key', 'ctrl+v', 'Return')
    wait_for((second/'pasted').exists, 'paste', desk.window)
    desk.xd('windowsize', '--sync', desk.windows()[0], 1000, 600)
    time.sleep(.5)
    desk.ready()
    desk.submit('stty size > smaller')
    wait_for(lambda: (second/'smaller').exists() and (second/'smaller').read_text(), 'new PTY size', desk.window)
    small = tuple(map(int, (second/'smaller').read_text().split()))
    assert small[0] < rows and small[1] < cols, f'{small} after shrinking from {(rows, cols)}'
    desk.shot('small')
    print(f'PASS: copy, paste, resize to {small[1]}x{small[0]} cells')

    known = set(desk.listing())
    if LINUX:  # Elsewhere the system holds the content itself.
        late_paste(desk, first, second, a, b)

    # Several lines wait for an answer, and their session ends. Its neighbour does not get them.
    third, = folders(desk.tmp, 'harbour')
    desk.create(third)
    c = desk.shell()
    ends, = set(desk.listing()) - known
    desk.copy(b'touch lines\ntouch lines\n')
    desk.xd('key', 'ctrl+v')
    desk.says('Paste 2 lines?')
    sp.run(desk.command + ['end', ends], env=desk.env | {'DISPLAY': ''}, timeout=20, stdout=sp.DEVNULL, check=True)
    wait_for(lambda: set(desk.listing()) == known, 'the end of the asking session', desk.window)
    desk.xd('sleep', '.6', 'key', 'Tab', 'key', 'Return', 'sleep', '.4')
    assert desk.shell() == b != c
    assert not any((folder/'lines').exists() for folder in (first, second, third))
    print('PASS: several lines that waited for an answer go to no other session')

    stop(desk.window)
    desk.open()
    reopened = set()
    for _ in range(2):
        desk.xd('key', 'ctrl+Page_Down')
        time.sleep(.6)
        reopened.add(desk.shell())
    assert reopened == {a, b}, 'reopening the window replaced a shell'
    print('PASS: a new window shows the same two processes')

    desk.xd('key', 'ctrl+shift+w')
    time.sleep(.3)
    desk.shot('end')
    assert len(desk.listing()) == 2, 'End must ask first'
    desk.xd('key', 'Escape')
    time.sleep(.2)
    assert len(desk.listing()) == 2, 'Escape must not end anything'
    desk.xd('key', 'ctrl+shift+w', 'Tab', 'Return')
    wait_for(lambda: len(desk.listing()) == 1, 'confirmed End', desk.window)
    print('PASS: End asks first and ends exactly one session')


def gone(pid):
    """Whether a process has ended, also when nobody has waited for it."""
    if WINDOWS:
        with contextlib.suppress(ProcessLookupError):
            return win.Handle(pid).ended(0)
        return True
    state = sp.run(['ps', '-o', 'state=', '-p', str(pid)], capture_output=True, text=True).stdout.strip()
    return not state or state.startswith('Z')


def pause(pid, on=True):
    """Let a process stand still, or go on."""
    if WINDOWS:
        win.Handle(pid, 0x800).pause(on)
    else:
        os.kill(pid, signal.SIGSTOP if on else signal.SIGCONT)


def ask_to_end(process):
    """As the system does it when the person signs out."""
    if WINDOWS:
        win.Handle(process.pid).send(signal.SIGTERM)
    else:
        process.send_signal(signal.SIGTERM)


def program(pid):
    """The file that a process runs. OSError when there is none."""
    if WINDOWS:
        return win.Handle(pid).program()
    if LINUX:
        return Path(os.readlink(f'/proc/{pid}/exe'))
    path = ctypes.create_string_buffer(4096)
    if ctypes.CDLL(None).proc_pidpath(pid, path, 4096) <= 0:
        raise ProcessLookupError(pid)
    return Path(path.value.decode())


def rebuild(path, name='another-build'):
    """Another build of a program: the same code with another hash."""
    if MAC:
        # The system ends a program whose bytes are not the signed ones.
        sp.run(['codesign', '--force', '--sign', '-', '--identifier', name, str(path)], check=True, stderr=sp.DEVNULL)
    else:
        with path.open('ab') as out:
            out.write(name.encode())


def arguments(pid):
    """The words that a process was started with, each with NUL after it."""
    if WINDOWS:
        return ''.join(word + '\0' for word in win.Handle(pid).arguments())
    if LINUX:
        return Path(f'/proc/{pid}/cmdline').read_bytes().decode()
    libc, name, size = ctypes.CDLL(None), (ctypes.c_int * 3)(1, 49, pid), ctypes.c_size_t(1 << 20)  # KERN_PROCARGS2
    room = ctypes.create_string_buffer(size.value)
    assert libc.sysctl(name, 3, room, ctypes.byref(size), None, 0) == 0, pid
    count, rest = struct.unpack('i', room.raw[:4])[0], room.raw[4:size.value]
    # The path of the program and NULs come first, the environment last.
    return b''.join(word + b'\0' for word in rest[rest.index(b'\0'):].lstrip(b'\0').split(b'\0')[:count]).decode()


def cpu_seconds(pid):
    if WINDOWS:
        return win.Handle(pid).cpu_seconds()
    if LINUX:
        return sum(map(int, Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[11:13])) / os.sysconf('SC_CLK_TCK')
    minutes, seconds = sp.check_output(['ps', '-o', 'time=', '-p', str(pid)], text=True).strip().rsplit(':', 1)
    return int(minutes) * 60 + float(seconds)


def cpu(pid, seconds):
    """CPU use of a process: total, then its busiest threads as text."""
    if not LINUX:
        before, start = cpu_seconds(pid), time.monotonic()
        time.sleep(seconds)
        return (cpu_seconds(pid) - before) / (time.monotonic() - start), 'all threads'

    def sample():
        used = {}
        for task in Path(f'/proc/{pid}/task').iterdir():
            name, fields = (task/'stat').read_text().split('(', 1)[1].rsplit(')', 1)
            fields = fields.split()
            used[task.name, name] = (int(fields[11]) + int(fields[12])) / os.sysconf('SC_CLK_TCK')
        return used
    before, start = sample(), time.monotonic()
    time.sleep(seconds)
    after, elapsed = sample(), time.monotonic() - start
    load = {task: (value - before.get(task, 0)) / elapsed for task, value in after.items()}
    busiest = sorted(load.items(), key=lambda item: -item[1])[:3]
    return sum(load.values()), ', '.join(f'{name} {value:.0%}' for (_, name), value in busiest)


OPENER = '''#!/bin/sh
printf '%s\\n' "$#" "$@" >> "$TEST_LINKS"
'''


def links(desk, tmp):
    """Replace the desktop's opener with one that only writes down what it gets."""
    if WINDOWS:
        return lambda: list(desk.display.opened())
    tools, = folders(tmp, 'opener')
    # On a Mac the window starts `/usr/bin/open`, and `mac_window.m` starts this one.
    opener = tools/('open' if MAC else 'xdg-open')
    opener.write_text(OPENER)
    opener.chmod(0o700)
    log = tmp/'links'
    log.touch()
    desk.env |= {'PATH': f'{tools}:{desk.env["PATH"]}', 'TEST_LINKS': str(log), 'OTTIRI_OPENER': str(opener)}
    return lambda: log.read_text().splitlines()


def cell(column, row):
    """The middle of a cell of the terminal, at the usual text size."""
    return 352 + 9 * column, 127 + 18 * row


def picture(desk, name, side=None):
    """Put an image into the clipboard, as a screenshot tool does. `side`: a large one that
    does not compress."""
    def chunk(kind, body):
        return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))
    width, height = (side, side) if side else (40, 30)
    rows = b''.join(b'\0' + (os.urandom(3 * side) if side else bytes([row, 80, 160]) * 40) for row in range(height))
    file = desk.tmp/name
    file.write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>2I5B', width, height, 8, 2, 0, 0, 0))
                     + chunk(b'IDAT', zlib.compress(rows)) + chunk(b'IEND', b''))
    desk.copy_picture(file)


def is_picture(file):
    data = file.read_bytes()
    return data.startswith(b'\x89PNG') and struct.unpack('>2I', data[16:24]) == (40, 30)


def mouse(desk):
    project, = folders(desk.tmp, 'riverbank')
    opened = links(desk, desk.tmp)
    desk.open()
    desk.create(project)

    # The program gets clicks and drags, and Shift keeps them for the window.
    desk.submit(f"clear; printf '\\033[?1002h\\033[?1006h'; {keys_for(4)} > got.part; "
                "printf '\\033[?1002l\\033[?1006l'; stty sane; mv got.part got")
    time.sleep(.7)
    desk.xd('mousemove', *cell(4, 2), 'click', 1, 'mousemove', *cell(6, 3), 'mousedown', 3, 'mousemove', *cell(9, 3),
            'mouseup', 3)
    desk.xd('keydown', 'shift', 'mousemove', *cell(1, 5), 'mousedown', 1, 'mousemove', *cell(8, 5), 'mouseup', 1,
            'keyup', 'shift')
    wait_for((project/'got').exists, 'mouse reports', desk.window)
    got = (project/'got').read_bytes().decode()
    assert got.startswith('\x1b[<0;5;3M\x1b[<0;5;3m\x1b[<2;7;4M') and got.endswith('\x1b[<2;10;4m'), repr(got)
    assert '\x1b[<34;10;4M' in got and ';6M' not in got, repr(got)
    print('PASS: a program gets clicks and drags; Shift keeps them for the window')

    desk.submit('clear; echo "first (made/by-mouse.txt) last"')
    time.sleep(.5)
    desk.xd('mousemove', *cell(12, 0), 'click', '--repeat', 2, '--delay', 60, 1)
    desk.shot('word')
    if LINUX:  # Elsewhere only the window itself knows of it.
        wait_for(lambda: desk.selected() == b'made/by-mouse.txt', 'the selected word', desk.window)
    desk.xd('type', '--delay', 8, '--', 'mkdir -p made; touch ')
    desk.xd('mousemove', *cell(40, 10), 'click', 2, 'sleep', '.5', 'key', 'Return')
    wait_for((project/'made/by-mouse.txt').exists, 'the word pasted with the middle button', desk.window)
    desk.submit('clear; echo touch by-line')
    time.sleep(.5)
    desk.xd('mousemove', *cell(3, 0), 'click', '--repeat', 3, '--delay', 60, 1, 'key', 'ctrl+c', 'sleep', '.3')
    desk.xd('mousemove', *cell(40, 10), 'click', 3, 'sleep', '.5', 'key', 'Return')
    wait_for((project/'by-line').exists, 'the line pasted with the right button', desk.window)
    print('PASS: double click takes a word, triple click a line; both paste with the mouse')

    # A selection keeps its text while output moves it.
    clip = lambda: desk.copied()
    desk.submit('clear; echo rm safe-words; (sleep 2; seq 60) &')
    time.sleep(.6)
    desk.xd('mousemove', *cell(4, 0), 'click', '--repeat', 2, '--delay', 60, 1, 'sleep', '2.5')
    desk.shot('moved')
    desk.xd('key', 'ctrl+c', 'sleep', '.4')
    assert clip() == b'safe-words', clip()
    # Typing ends a selection: Ctrl+C interrupts again.
    desk.submit('clear; echo rm other-words')
    time.sleep(.5)
    desk.xd('mousemove', *cell(4, 0), 'click', '--repeat', 2, '--delay', 60, 1)
    desk.submit('sleep 100')
    desk.xd('sleep', '.4', 'key', 'control+c')
    desk.ready()
    desk.submit('touch interrupted')
    wait_for((project/'interrupted').exists, 'the interrupt after typing', desk.window)
    assert clip() == b'safe-words', clip()
    print('PASS: a selection stays with its text, and typing ends it')

    # A program without bracketed paste gets several lines only after a decision.
    desk.copy(b'one\ntwo\n')
    desk.submit('cat > lines')
    time.sleep(.5)
    desk.xd('key', 'ctrl+v', 'sleep', '.6')
    desk.shot('paste-question')
    desk.xd('key', 'Return', 'sleep', '.4')  # Cancel has the focus.
    assert (project/'lines').read_bytes() == b''
    desk.xd('key', 'ctrl+v', 'sleep', '.6', 'key', 'Tab', 'key', 'Return', 'sleep', '.4')
    desk.shot('paste-done')
    desk.xd('key', 'control+d')
    wait_for(lambda: (project/'lines').read_bytes() == b'one\ntwo\n', 'the pasted lines', desk.window)
    print('PASS: several lines are pasted into a plain program only after a decision')

    # The wheel in a full-screen program without the mouse, and its copy to the clipboard.
    desk.submit(f"clear; printf '\\033[?1049h\\033]52;c;ZnJvbS1hLXByb2dyYW0=\\007'; "
                f"{keys_for(3)} > wheel.part; printf '\\033[?1049l'; stty sane; mv wheel.part wheel")
    time.sleep(.7)
    desk.xd('mousemove', *cell(5, 5), 'click', 4)
    wait_for((project/'wheel').exists, 'the wheel', desk.window)
    keys = (project/'wheel').read_bytes()
    # Three lines for a notch. A simulated one counts twice under X11, a real one does not, and a
    # Mac makes it longer by itself.
    notches = len(keys) / 9
    assert keys == b'\x1b[A' * (len(keys) // 3) and (notches >= 1 if MAC else notches == (1 if WINDOWS else 2)), keys
    assert clip() == b'from-a-program', clip()
    print('PASS: the wheel moves a full-screen program, and a program can copy')

    file = 'C:/Windows/win.ini' if WINDOWS else '/etc/passwd'
    desk.submit("clear; echo 'see https://e.test/a?b=1&c=$(touch bad), ok'; "
                "printf '\\033]8;;https://e.test/hidden\\033\\\\name\\033]8;;\\033\\\\ "
                f"\\033]8;;file:///{file.lstrip('/')}\\033\\\\file\\033]8;;\\033\\\\\\n'")
    time.sleep(.7)
    desk.click(*cell(8, 0))
    assert not opened(), 'a click without Ctrl opened a link'
    for at in ((8, 0), (1, 1), (6, 1)):
        desk.xd('keydown', 'ctrl', 'mousemove', *cell(*at), 'click', 1, 'keyup', 'ctrl', 'sleep', '.5')
    desk.shot('links')
    assert opened() == ['1', 'https://e.test/a?b=1&c=$(touch', '1', 'https://e.test/hidden', '1', str(Path(file).resolve())], opened()
    assert not (project/'bad').exists()
    desk.submit('"$BROWSER" https://e.test/from-a-program; "$BROWSER" file:///etc/passwd; echo $? > refused')
    wait_for((project/'refused').exists, 'the second link refused', desk.window)
    wait_for(lambda: opened()[6:] == ['1', 'https://e.test/from-a-program'], 'the link of a program', desk.window)
    assert (project/'refused').read_text() != '0\n'
    print('PASS: Ctrl+click and programs open web links, as one argument; nothing else opens')

    picture(desk, 'shot.png')
    desk.xd('type', '--delay', 8, '--', 'cp ')
    desk.xd('key', 'ctrl+v', 'sleep', '1.5')
    desk.shot('image')
    desk.submit('pasted.png')
    wait_for((project/'pasted.png').exists, 'the pasted image', desk.window)
    assert is_picture(project/'pasted.png')
    print('PASS: an image in the clipboard is pasted as a file')

    # Another format goes as it is.
    jpeg = desk.tmp/'photo.jpg'
    jpeg.write_bytes(b'\xff\xd8\xff\xe0\0\x10JFIF\0' + bytes(range(256)) + b'\xff\xd9')
    if WINDOWS:  # No program offers a JPEG alone there, but the Explorer copies files.
        desk.display.copy_file(jpeg)
    else:
        desk.copy_picture(jpeg, 'image/jpeg')
    desk.xd('type', '--delay', 8, '--', 'cp ')
    desk.xd('key', 'ctrl+v')
    desk.submit('pasted.jpg')
    wait_for((project/'pasted.jpg').exists, 'the pasted JPEG', desk.window)
    time.sleep(.3)
    assert (project/'pasted.jpg').read_bytes() == jpeg.read_bytes()

    # xclip sends more than about 1 MB in parts, as many programs do.
    picture(desk, 'large.png', 1500)
    desk.xd('type', '--delay', 8, '--', 'cp ')
    # No pause: what is typed right after it must wait for the image.
    desk.xd('key', 'ctrl+v')
    desk.submit('pasted-large.png')
    desk.xd('sleep', '2')
    desk.shot('large-image')
    large = (desk.tmp/'large.png').read_bytes()
    copy = project/'pasted-large.png'
    wait_for(lambda: copy.exists() and copy.stat().st_size >= (6_000_000 if WINDOWS else len(large)), 'the pasted large image', desk.window)
    pasted = copy.read_bytes()
    # Windows gives the picture itself, not the file that a program made of it.
    assert len(large) > 6_000_000 and (pasted[:24] == large[:24] if WINDOWS else pasted == large)
    if LINUX:
        again = sp.run(['xclip', '-selection', 'clipboard', '-t', 'image/png', '-o'], env=desk.env, timeout=10, capture_output=True)
        assert again.stdout == large, 'the clipboard is broken for other programs'
    print(f'PASS: an image of {len(large) / 1e6:.1f} MB is pasted unchanged')

    def size(name):
        desk.ready()
        desk.submit(f'stty size > {name}.part; mv {name}.part {name}')
        wait_for((project/name).exists, name, desk.window)
        return [int(number) for number in (project/name).read_text().split()]
    time.sleep(6)  # The hint about the refused link takes rows until it goes away.
    usual = size('usual')
    assert usual[0] == 43, 'the hint stayed'
    desk.xd('key', 'ctrl+plus', 'ctrl+plus', 'ctrl+plus', 'ctrl+plus', 'sleep', '.5')
    larger = size('larger')
    desk.shot('larger')
    assert larger[0] < usual[0] and larger[1] < usual[1], (usual, larger)
    stop(desk.window)
    desk.open()
    time.sleep(1)
    desk.click(150, 190)
    time.sleep(1)
    again = size('again')
    assert again == larger, f'the text size was forgotten: {usual}, {larger}, {again}'
    desk.xd('key', 'ctrl+0', 'sleep', '.5')
    assert size('back') == usual
    print(f'PASS: text size {usual} to {larger}, kept for the next window, and back')


def faults(desk):
    first, second = repositories(desk.tmp, 'riverbank', 'beacon')
    desk.open()
    desk.create(first)
    desk.create(second)
    b = desk.shell()
    assert b[0] == second

    # Tree rows by mouse. New sessions may sort either way, so find each project's row.
    rows = {}
    for y in (190, 246):
        desk.click(150, y)
        rows[desk.shell()[0]] = y
    assert set(rows) == {first, second}, 'two rows must reach two shells'
    # Project menu: "All projects", then the projects by name.
    desk.click(235, 34)
    desk.shot('projects')
    desk.click(235, 182)
    desk.shot('filtered')
    desk.click(150, 190)
    assert desk.shell()[0] == max(first, second), 'the filter shows the wrong project'
    desk.click(235, 34)
    desk.click(235, 86)
    print('PASS: rows and project filter by mouse')

    for number in range(18):
        desk.new_shell(first)
    count = len(desk.listing())
    seen = set()
    for _ in range(count):
        desk.xd('key', 'ctrl+Page_Down')
        time.sleep(.25)
        seen.add(desk.shell()[1])
    assert len(seen) == count, f'{len(seen)} of {count} sessions reached'
    desk.shot('many')
    time.sleep(1)
    idle, _ = cpu(desk.window.pid, 4)
    assert idle < .03, f'an idle window uses {idle:.1%} CPU'
    print(f'PASS: {count} sessions, each reached once; idle window {idle:.1%} CPU')

    desk.submit('yes "sustained output 0123456789"')
    time.sleep(1)
    load, threads = cpu(desk.window.pid, 5)
    desk.shot('sustained')
    start = time.monotonic()
    desk.xd('key', 'control+c')
    desk.shell()
    print(f'PASS: interrupted sustained output in {time.monotonic() - start:.1f} s; window {load:.0%} CPU ({threads})')

    pid = desk.host_pid()
    desk.signal_host(signal.SIGKILL)
    wait_for(lambda: gone(pid), 'Host death')
    time.sleep(1)
    desk.xd('type', '--delay', 8, '--', 'must-not-arrive')
    desk.shot('offline')
    assert desk.window.poll() is None, 'the window must survive its Host'
    again = sp.Popen([str(desk.daemon), *desk.command[1:], 'serve'], env=desk.env, cwd=desk.tmp,
                     stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    desk.watch(again.pid)
    try:
        time.sleep(6)
        desk.shot('returned')
        folder, _ = desk.shell()
        assert folder in (first, second)
        desk.submit('fc -l 2>/dev/null; echo still usable')
        desk.shot('usable')
        print('PASS: the window outlives its Host and works again after it returns')
    finally:
        stop(again)


SSH = '''#!/bin/sh
# Stands in for ssh and sshd: run the command as another account of this test.
while [ "$1" != -- ]; do shift; done
[ ! -e "$TEST_ROOT/cut-$2" ] || { echo "ssh: connect to host $2: No route to host" >&2; exit 255; }
echo $$ >> "$TEST_ROOT/links-$2"
printf %s "$3" > "$TEST_ROOT/command-$2"
exec env -i PATH="$TEST_ROOT/$2/bin:/usr/bin:/bin" HOME="$TEST_ROOT/$2" SHELL=/bin/sh LANG=C.UTF-8 \\
  LD_LIBRARY_PATH="$LD_LIBRARY_PATH" /bin/sh -c "$3"
'''


def fake_ssh(desk, tools):
    """The window finds this one first."""
    if WINDOWS:
        win.fake_ssh(tools)
    else:
        (tools/'ssh').write_text(SSH)
        (tools/'ssh').chmod(0o700)
    desk.env |= {'PATH': f'{tools}{os.pathsep}{desk.env["PATH"]}', 'TEST_ROOT': str(desk.tmp)}


def environment_of(account, desk):
    """What a program of another account of this test starts with."""
    if WINDOWS:
        return own_environment(account) | {'SHELL': SHELL, 'LANG': 'C.UTF-8'}
    return {'PATH': '/usr/bin:/bin', 'SHELL': '/bin/sh', 'LANG': 'C.UTF-8', 'HOME': str(account),
            'LD_LIBRARY_PATH': desk.env.get('LD_LIBRARY_PATH', '')}


def second_host(desk, account, tools, *options, env=()):
    """An Ottiri Host of another account, reached as `tower` over the fake `ssh`."""
    fake_ssh(desk, tools)
    (account/'bin').mkdir()
    # Not a copy of the local Host's file: the bridge accepts only its own executable.
    program = installed(desk.daemon, account/'bin')
    host = sp.Popen([program, *options, '--profile', account/'.ottiri-local', 'serve'], cwd=account,
                    env=environment_of(account, desk) | {'OTTIRI_LOCAL_RELAY': '1'} | dict(env),
                    stdout=(desk.tmp/'second-host.log').open('wb'), stderr=sp.STDOUT)
    try:
        wait_for((account/'.ottiri-local/xdg/state/host.running').exists, 'the other Host', host)
    except BaseException:
        stop(host)
        raise
    return host


def open_add(desk):
    """Settings, Computers, Add."""
    desk.click(1210, 34)
    desk.click(1016, 192)


def add_ssh(desk, target):
    """Save an SSH Host. Settings stays open and shows the list."""
    open_add(desk)
    # The field is a little lower in a window that is in a Ring.
    desk.click(640, 487)
    desk.submit(target)


def device_menu(desk, row, entry=None, danger=False):
    """The menu of one computer in Settings, and one of its entries. `danger`: below the line."""
    desk.click(1066, 251 + 58 * row)
    time.sleep(1 if WINDOWS else .3)
    if entry is not None:
        desk.click(970, 296 + 58 * row + 34 * entry + (9 if danger and entry else 0))
        time.sleep(.3)


def add_host(desk, target):
    add_ssh(desk, target)
    wait_for((desk.tmp/f'links-{target}').exists, f'link to {target}', desk.window)
    time.sleep(1.5)
    desk.xd('key', 'Escape')


def daemons_of(home):
    """Processes that serve this account, whatever their executable is."""
    if WINDOWS:
        # The profile stands behind the program.
        found = []
        for pid in win.everything():
            with contextlib.suppress(OSError, ProcessLookupError):
                words = win.Handle(pid).arguments()
                if 'serve' in words and any(str(home).lower() in word.replace('\\', '/').lower() for word in words):
                    found.append(pid)
        return found
    if MAC:
        lines = sp.run(['ps', '-axwwE', '-o', 'pid=,command='], capture_output=True, text=True).stdout.splitlines()
        return [int(line.split()[0]) for line in lines if ' serve ' in line and f' HOME={home} ' in f'{line} ']
    found = []
    for process in Path('/proc').glob('[0-9]*'):
        try:
            if b'serve' in (process/'cmdline').read_bytes().split(b'\0') and \
                    f'HOME={home}'.encode() in (process/'environ').read_bytes().split(b'\0'):
                found.append(int(process.name))
        except OSError:
            pass
    return found


# Where the terminal shows its first line.
FIRST_LINE = 360, 115, 200, 14


def types_on(desk, work, name, begin, end, seconds):
    """Type without a pause while the connection is gone for `seconds`. Every letter arrives, once and in order."""
    got = work/f'typed-{name}'
    desk.ready()
    desk.submit(f'cat > {got.name}')
    wait_for(got.exists, got.name, desk.window)
    words = ' '.join(f'{number:03}' for number in range(55))
    typist = threading.Thread(target=desk.xd, args=('type', '--delay', 25, '--', words))
    typist.start()
    try:
        time.sleep(.8)
        begin()
        time.sleep(seconds)
    finally:
        end()
        typist.join()
    desk.xd('key', 'Return')
    wait_for(lambda: got.read_text().endswith('\n'), f'what was typed: {name}', desk.window, seconds=20)
    desk.xd('key', 'control+d')
    assert got.read_text() == words + '\n', (name, got.read_text())
    # It has arrived before the next cut.
    desk.submit(f'touch {got.name}-over')
    wait_for((work/f'{got.name}-over').exists, 'the shell is back', desk.window)


def keeps(desk, still, work):
    for seconds in (1, 2, 3, 4):
        types_on(desk, work, f'{seconds}-s', lambda: pause(still), lambda: pause(still, False), seconds)
    print('PASS: typing goes on while the connection stops for 1 to 4 seconds; every letter arrives once and in order')


def silent(desk, still, work, links=None, typing=False):
    """The connection to the Host in view stays open, but nothing comes any more, because the process
    `still` stands still. `typing`: it is noticed once a person types. `links`: a file that grows with each connection."""
    count = lambda: links and links.read_text()
    for name in ('before', 'after'):
        (work/name).unlink(missing_ok=True)
    size = lambda name: (desk.submit(f'stty size > {name}'), wait_for((work/name).exists, name, desk.window), time.sleep(.3), (work/name).read_text())[-1]
    desk.submit('clear; echo ' + 'M' * 24)
    before, connected = size('before'), count()
    desk.submit('clear; echo ' + 'M' * 24)
    time.sleep(1)
    bright = desk.ink(*FIRST_LINE)
    assert bright > 40
    dark = lambda: desk.ink(*FIRST_LINE) < bright / 4
    # An idle shell is no lost connection.
    for _ in range(20):
        time.sleep(.5)
        assert not dark(), 'a connection that works is shown as lost'

    def stand_still(seconds):
        pause(still)
        start = time.monotonic()
        if typing:
            desk.submit('true')
        try:
            wait_for(dark, 'the terminal says that the connection is lost', desk.window, seconds=8)
            shown = time.monotonic() - start
            desk.submit(f'touch typed-in-{seconds}')
            time.sleep(max(0, seconds - shown))
            desk.shot(f'silent-{seconds}')
        finally:
            pause(still, False)
        start = time.monotonic()
        wait_for(lambda: not dark(), 'the terminal is back', desk.window, seconds=20)
        print(f'shown after {shown:.1f} s, back {time.monotonic() - start:.1f} s after the Host')
        assert shown < 4.5, shown
        time.sleep(1.5)

    stand_still(5)
    assert count() == connected, 'a short gap costs a new connection'
    wait_for((work/'typed-in-5').exists, 'what was typed in a short gap', desk.window)
    stand_still(12)
    assert not links or count() != connected, 'the dead connection was kept'
    desk.shot('silent-back')
    assert size('after') == before, 'the terminal changed its size'
    assert not (work/'typed-in-12').exists(), 'typed into a lost connection, and it came later'
    print('PASS: a connection that goes silent shows in the terminal, comes back by itself, and only what was typed in a short gap arrives')


def remote(desk):
    tower, barn = folders(desk.tmp, 'tower', 'barn')
    tools, = folders(desk.tmp, 'tools')
    fake_ssh(desk, tools)
    # One on the PATH, one where the installer links it.
    programs = {'tower': tower/'bin'/desk.daemon.name, 'barn': barn/'.local/bin'/desk.daemon.name}
    for name, program in programs.items():
        program.parent.mkdir(parents=True)
        (desk.tmp/name/'work').mkdir()
        # Not a copy of the local Host's file: the bridge accepts only its own executable.
        installed(desk.daemon, program.parent)
    hosts = {}

    def start(name):
        account = desk.tmp/name
        command = [programs[name], '--profile', account/'.ottiri-local', 'serve']
        log = open(desk.tmp/f'{name}.log', 'ab')
        hosts[name] = sp.Popen(command, env=environment_of(account, desk) | {'BASH_SILENCE_DEPRECATION_WARNING': '1'}, cwd=account, stdout=log, stderr=log)

    def add(target):
        links = desk.tmp/f'links-{target}'
        add_ssh(desk, target)
        wait_for(links.exists, f'link to {target}', desk.window)
        time.sleep(1.5)
        desk.shot(f'hosts-{target}')
        desk.xd('key', 'Escape')

    def link_of(name):
        link = (desk.tmp/f'links-{name}').read_text().split()[-1]
        # The remote command can be a child of that shell. It holds the same pipes.
        children = win.below(int(link)) if WINDOWS else sp.run(['pgrep', '-P', link], capture_output=True, text=True).stdout.split()
        return [int(pid) for pid in (link, *children)]

    def cut(name):
        """Lose the network: the link dies and new ones fail."""
        (desk.tmp/f'cut-{name}').touch()
        for pid in link_of(name):
            os.kill(pid, signal.SIGKILL)

    try:
        start('tower')
        start('barn')
        for name, host in hosts.items():
            wait_for((desk.tmp/name/'.ottiri-local/xdg/state/host.running').exists, name, host)
        desk.open()
        add('tower')
        add('barn')
        # Both are still there after the window and this computer's Host start again.
        stop(desk.window)
        desk.signal_host(signal.SIGTERM)
        wait_for(lambda: desk.host_ended(0), 'Host stop')
        before = {name: (desk.tmp/f'links-{name}').read_text() for name in ('tower', 'barn')}
        desk.open()
        for name, links in before.items():
            wait_for(lambda: (desk.tmp/f'links-{name}').read_text() != links, f'{name} after a restart', desk.window)
        time.sleep(1.5)
        print('PASS: saved Hosts survive a restart of the window and the Host')
        shells = {'tower': desk.create_on(2, tower/'work'), 'barn': desk.create_on(1, barn/'work')}
        desk.shot('remote')
        print('PASS: added two Hosts, one new shell on each')

        # A program asks where the cursor is. Exactly one answer may arrive, whoever gives it.
        for name in ('barn', 'tower'):
            out = desk.tmp/name/'work/answer'
            desk.submit("stty raw -echo min 0 time 0; printf '\\033[6n'; sleep 1; dd"
                        " bs=100 count=1 2>/dev/null > answer; stty sane; touch done")
            wait_for((out.parent/'done').exists, f'query on {name}', desk.window)
            answer = out.read_bytes()
            assert answer.count(b'R') == 1 and answer.startswith(b'\x1b['), (name, answer)
            desk.xd('key', 'ctrl+Page_Up')
            time.sleep(.5)
        print('PASS: terminal queries get one answer from either Host')

        # Lose each link during output, with input typed while it is gone.
        for name in ('tower', 'barn'):
            work = desk.tmp/name/'work'
            for _ in range(3):
                if desk.shell()[0] == work:
                    break
                desk.xd('key', 'ctrl+Page_Down')
                time.sleep(.5)
            desk.submit('echo once >> writes; i=0; while [ $i -lt 40 ]; do i=$((i+1)); echo tick $i; sleep .1; done')
            time.sleep(.5)
            cut(name)
            time.sleep(1)
            desk.submit('echo lost >> writes')
            time.sleep(1)
            desk.shot(f'cut-{name}')
            # The start of the last output is still there: its letters are on the screen. Git Bash begins with an empty line.
            assert desk.ink(*FIRST_LINE[:3], 50) > 40, f'the last output of {name} is gone'
            time.sleep(5)
            (desk.tmp/f'cut-{name}').unlink()
            links = (desk.tmp/f'links-{name}').read_text()
            until = time.monotonic() + 40
            while (desk.tmp/f'links-{name}').read_text() == links:
                assert time.monotonic() < until, f'no reconnect to {name}'
                time.sleep(.2)
            time.sleep(1.5)
            assert desk.shell() == (work, shells[name]), 'another shell after reconnect'
            assert (work/'writes').read_text() == 'once\n', (work/'writes').read_text()
            desk.shot(f'back-{name}')
        print('PASS: both links lost during output; same shells back, nothing typed twice or late')

        silent(desk, hosts['barn'].pid, desk.tmp/'barn/work', desk.tmp/'links-barn')
        keeps(desk, hosts['barn'].pid, desk.tmp/'barn/work')

        # The link stops and then dies, with keys in it that the Host never got.
        def stops_and_dies():
            for pid in link_of('barn'):
                pause(pid)
            time.sleep(1)
            cut('barn')
        for seconds in (0, 1):
            types_on(desk, desk.tmp/'barn/work', f'cut-{seconds}', stops_and_dies, (desk.tmp/'cut-barn').unlink, seconds)
        print('PASS: the same when the link dies with keys in it and a new one is made')

        stop(hosts['barn'])
        before = len((desk.tmp/'links-barn').read_text().split())
        wait_for(lambda: len((desk.tmp/'links-barn').read_text().split()) > before, 'a retry', desk.window)
        time.sleep(1)
        assert daemons_of(barn) == [], 'the window started a Host'
        desk.shot('barn-stopped')
        time.sleep(12)
        desk.shot('barn-offline')
        print('PASS: a stopped Host stays stopped')
    finally:
        for process in hosts.values():
            stop(process)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable assertions')
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('part', choices=('daily', 'mouse', 'faults', 'remote'))
    parser.add_argument('--shots', type=Path, help='existing directory for screenshots')
    args = parser.parse_args()
    for tool in ('Xvfb', 'xdotool', 'xclip') if LINUX else ('clang',) if MAC else ():
        if not shutil.which(tool):
            raise SystemExit(f'Missing {tool}')
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=WINDOWS) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            if args.part == 'remote':
                remote(desk)
            else:
                {'daily': daily, 'mouse': mouse, 'faults': faults}[args.part](desk)
        except BaseException:
            with contextlib.suppress(Exception):
                desk.shot('failed')
            raise
        finally:
            desk.close()
