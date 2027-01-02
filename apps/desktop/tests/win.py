"""The window of the tests on Windows. It takes the commands of `xdotool`, as `mac.py` does.

`python win.py FOLDER` runs the tests that stand in FOLDER/tests, one per line after its name. Each has a desktop
of its own, which nobody sees: a test needs no screen and reaches no other program. The clipboard is one for
all of them, so the tests that use it wait for each other. Windows draws only what fits on its
screen, which must be larger than 1440 x 900."""
import contextlib
import ctypes as c
from ctypes import wintypes as w
import os
from pathlib import Path, WindowsPath
import re
import signal
import socket
import struct
import subprocess as sp
import sys
import threading
import time
import zlib

import mac

signal.SIGKILL = 9
user, gdi, kernel = (c.WinDLL(name, use_last_error=True) for name in ('user32', 'gdi32', 'kernel32'))
for call in (user.CreateDesktopW, user.OpenDesktopW, user.GetThreadDesktop, user.SetClipboardData, user.GetClipboardData, user.CreateWindowExW,
             gdi.CreateCompatibleDC, gdi.CreateDIBSection, gdi.SelectObject, kernel.OpenProcess, kernel.CreateMutexW,
             kernel.GlobalAlloc, kernel.GlobalLock, kernel.OpenEventW, kernel.OpenThread):
    call.restype = c.c_void_p
kernel.VirtualQueryEx.restype = kernel.GlobalSize.restype = c.c_size_t
user.SendMessageTimeoutW.argtypes = (w.HWND, w.UINT, w.WPARAM, w.LPARAM, w.UINT, w.UINT, c.c_void_p)
user.PostMessageW.argtypes = (w.HWND, w.UINT, w.WPARAM, w.LPARAM)
user.SetClipboardData.argtypes = (w.UINT, c.c_void_p)
for call in (kernel.GlobalLock, kernel.GlobalUnlock, kernel.GlobalSize, kernel.CloseHandle, kernel.SetEvent, kernel.ReleaseMutex, gdi.DeleteObject, gdi.DeleteDC):
    call.argtypes = (c.c_void_p,)
user.SetProcessDpiAwarenessContext(c.c_void_p(-4))

BASH = 'C:/Program Files/Git/usr/bin/bash.exe'
SHIFT, CONTROL, ALT = 0x10, 0x11, 0x12
HELD = {'shift': SHIFT, 'control': CONTROL, 'ctrl': CONTROL, 'alt': ALT}
# The number of the key, and whether it is one of those that the keyboard says apart ("extended").
NAMED = {'Return': 13, 'Tab': 9, 'space': 32, 'BackSpace': 8, 'Escape': 27, 'Home': 36, 'End': 35, 'Page_Up': 33, 'Prior': 33,
         'Page_Down': 34, 'Next': 34, 'Left': 37, 'Up': 38, 'Right': 39, 'Down': 40, 'Delete': 46, 'Insert': 45,
         **{f'F{number}': 111 + number for number in range(1, 13)}}
EXTENDED = {33, 34, 35, 36, 37, 38, 39, 40, 45, 46}
LETTERS = {'plus': '+', 'minus': '-', 'comma': ',', 'slash': '/', 'at': '@'}
KEYDOWN, KEYUP, SYSKEYDOWN, SYSKEYUP = 0x100, 0x101, 0x104, 0x105


class ShellPath(WindowsPath):
    """A path that Git Bash takes as well: it has no backslash."""

    def __str__(self):
        return super().__str__().replace('\\', '/')

    def __eq__(self, other):
        return isinstance(other, Path) and self.as_posix().lower() == other.as_posix().lower()

    def __hash__(self):
        return hash(self.as_posix().lower())


def failed(what):
    return c.WinError(c.get_last_error(), what)


class Handle:
    """A process of the tests."""

    def __init__(self, pid, more=0):
        self.pid = pid
        self.handle = c.c_void_p(kernel.OpenProcess(0x101411 | more, False, pid))  # end, read, ask, wait
        if not self.handle:
            raise ProcessLookupError(pid)

    def send(self, number):
        if number == signal.SIGTERM:
            event = kernel.OpenEventW(2, False, f'Local\\ottiri-stop-{self.pid}')
            if event:
                kernel.SetEvent(event)
                kernel.CloseHandle(event)
                return
        kernel.TerminateProcess(self.handle, 9)

    def pause(self, on):
        (c.WinDLL('ntdll').NtSuspendProcess if on else c.WinDLL('ntdll').NtResumeProcess)(self.handle)

    def ended(self, wait):
        return kernel.WaitForSingleObject(self.handle, int(wait * 1000)) == 0

    # As a process of Python, for a window that another one started.
    returncode, args = None, ['the window']

    def poll(self):
        return 0 if self.ended(0) else None

    def wait(self, timeout=None):
        if not self.ended(timeout or 60):
            raise sp.TimeoutExpired('the window', timeout)

    def terminate(self):
        self.send(signal.SIGKILL)

    kill = terminate

    def close(self):
        kernel.CloseHandle(self.handle)

    def program(self):
        room, size = c.create_unicode_buffer(1000), w.DWORD(1000)
        if not kernel.QueryFullProcessImageNameW(self.handle, 0, room, c.byref(size)):
            raise ProcessLookupError(self.pid)
        return Path(room.value)

    def arguments(self):
        room, size, count = c.create_string_buffer(1 << 17), w.ULONG(), c.c_int()
        if c.windll.ntdll.NtQueryInformationProcess(self.handle, 60, room, len(room), c.byref(size)):
            raise ProcessLookupError(self.pid)
        split = c.windll.shell32.CommandLineToArgvW
        split.restype = c.POINTER(w.LPWSTR)
        words = split(c.c_wchar_p(c.c_void_p.from_buffer(room, 8).value), c.byref(count))
        return list(words[:count.value])

    def cpu_seconds(self):
        times = (c.c_ulonglong * 4)()
        kernel.GetProcessTimes(self.handle, *(c.byref(times, 8 * at) for at in range(4)))
        return (times[2] + times[3]) / 1e7

    def memory(self):
        """What the program can change, piece by piece."""
        class Region(c.Structure):
            _fields_ = [('base', c.c_size_t), ('whole', c.c_size_t), ('first', w.DWORD), ('part', w.WORD), ('size', c.c_size_t),
                        ('state', w.DWORD), ('rights', w.DWORD), ('kind', w.DWORD)]
        at, region = 0, Region()
        while kernel.VirtualQueryEx(self.handle, c.c_void_p(at), c.byref(region), c.sizeof(region)):
            at = region.base + region.size
            if region.state == 0x1000 and region.rights in (4, 0x40) and region.size < 1 << 30:
                room, got = c.create_string_buffer(region.size), c.c_size_t()
                kernel.ReadProcessMemory(self.handle, c.c_void_p(region.base), room, c.c_size_t(region.size), c.byref(got))
                yield room.raw[:got.value]


# What stands in for ShellExecuteW: it writes down the third argument and says that all went well.
OPENER = bytes.fromhex('565748b8'), bytes.fromhex('b901000000f0480fc10883e13f48c1e10c488dbc08001000004c89c6b9d007000066ad66ab6685c07404ffc975f3b82a0000005f5ec3')


class Opener:
    """What a window opens on the desktop. Nothing is opened: the program only believes it."""

    def __init__(self, pid):
        self.window, self.seen = Handle(pid, 0x28), 0  # change its memory
        kernel.VirtualAllocEx.restype, kernel.GetProcAddress.restype = c.c_void_p, c.c_void_p
        kernel.GetModuleHandleW.restype = c.c_void_p
        kernel.GetProcAddress.argtypes = (c.c_void_p, c.c_char_p)
        self.room = kernel.VirtualAllocEx(self.window.handle, None, c.c_size_t(65 << 12), 0x3000, 4)
        # The libraries of the system lie at the same place in every process.
        c.WinDLL('shell32')
        place = kernel.GetProcAddress(kernel.GetModuleHandleW('shell32'), b'ShellExecuteW')
        code = OPENER[0] + struct.pack('<Q', self.room) + OPENER[1]
        old = w.DWORD()
        until = time.monotonic() + 5
        # A program that has just started may not have the library yet.
        while not (self.room and kernel.VirtualProtectEx(self.window.handle, c.c_void_p(place), c.c_size_t(len(code)), 0x40, c.byref(old))
                   and kernel.WriteProcessMemory(self.window.handle, c.c_void_p(place), code, c.c_size_t(len(code)), None)):
            if time.monotonic() > until:
                raise failed('the opener')
            time.sleep(.1)

    def read(self, at, size):
        room = c.create_string_buffer(size)
        got = kernel.ReadProcessMemory(self.window.handle, c.c_void_p(self.room + at), room, c.c_size_t(size), None)
        return room.raw if got else bytes(size)

    def new(self):
        """What it was asked since the last time."""
        count, found = struct.unpack('<Q', self.read(0, 8))[0], []
        if count > self.seen:
            time.sleep(.05)
        for number in range(self.seen, count):
            found.append(self.read((number % 64 + 1) << 12, 4000).decode('utf-16-le', 'replace').split('\0')[0])
        self.seen = max(count, self.seen)
        return found


class Clipboard:
    """One for all tests: the first use waits until no other test has it, and keeps it to the end."""

    def __init__(self):
        self.turn = self.window = None

    def take(self):
        if not self.turn:
            self.turn = kernel.CreateMutexW(None, False, 'Local\\ottiri-test-clipboard')
            assert kernel.WaitForSingleObject(c.c_void_p(self.turn), 500_000) in (0, 0x80), 'the clipboard is not free'
            self.window = user.CreateWindowExW(0, 'Static', None, 0, 0, 0, 0, 0, w.HWND(-3), None, None, None)

    @contextlib.contextmanager
    def open(self):
        self.take()
        until = time.monotonic() + 5
        while not user.OpenClipboard(w.HWND(self.window)):
            if time.monotonic() > until:
                raise failed('the clipboard')
            time.sleep(.01)
        try:
            yield
        finally:
            user.CloseClipboard()

    def get(self, kind):
        with self.open():
            memory = c.c_void_p(user.GetClipboardData(kind))
            if not memory:
                return b''
            data = c.string_at(kernel.GlobalLock(memory), kernel.GlobalSize(memory))
            kernel.GlobalUnlock(memory)
            return data

    def put(self, *contents):
        with self.open():
            user.EmptyClipboard()
            for kind, data in contents:
                memory = c.c_void_p(kernel.GlobalAlloc(2, c.c_size_t(len(data))))
                c.memmove(kernel.GlobalLock(memory), data, len(data))
                kernel.GlobalUnlock(memory)
                if not user.SetClipboardData(kind, memory):
                    raise failed('the clipboard')


class Screen(mac.Screen):
    """A window has the number of its handle as its name."""

    def __init__(self):
        self.window, self.down, self.at, self.pressed, self.joined, self.mark = None, [], (0, 0), 0, set(), 0
        self.clipboard = Clipboard()
        self.openers, self.asked = [], []
        self.state = (c.c_ubyte * 256)()

    @property
    def handle(self):
        return w.HWND(int(self.window))

    def process(self, window=None):
        pid = w.DWORD()
        user.GetWindowThreadProcessId(w.HWND(int(window or self.window)), c.byref(pid))
        return pid.value

    def title(self, window):
        name = c.create_unicode_buffer(200)
        user.GetWindowTextW(w.HWND(int(window)), name, 200)
        return name.value

    def windows(self):
        found = []

        def one(window, _):
            name, area = c.create_unicode_buffer(100), w.RECT()
            user.GetWindowTextW(w.HWND(window), name, 100)
            user.GetClientRect(w.HWND(window), c.byref(area))
            if user.IsWindowVisible(w.HWND(window)) and 'Ottiri' in name.value and area.right > 300:
                found.append(str(window))
            return True
        user.EnumDesktopWindows(c.c_void_p(user.GetThreadDesktop(kernel.GetCurrentThreadId())),
                                c.WINFUNCTYPE(w.BOOL, w.HWND, w.LPARAM)(one), 0)
        return sorted(found, key=int)

    def settle(self):
        """Wait until the window has taken everything that was sent before. Only the window sets this
        number, which stands for a shortcut that nobody uses. Twice: a key makes a letter first."""
        for _ in range(2):
            self.mark = self.mark % 12 + 1
            wanted, until = 0x7B + self.mark, time.monotonic() + 30
            user.PostMessageW(self.handle, 0x32, wanted, 0)
            while self.sent(0x33) & 0xff != wanted:
                if time.monotonic() > until or not user.IsWindow(self.handle):
                    raise RuntimeError('the window does not answer')
                time.sleep(.001)

    def sent(self, message, first=0, second=0):
        result = c.c_size_t()
        user.SendMessageTimeoutW(self.handle, message, first, second, 0, 30_000, c.byref(result))
        return result.value

    def post(self, message, first=0, second=0):
        if not user.PostMessageW(self.handle, message, first, second):
            raise failed('the window ended')

    def keys(self):
        """Say which keys are down. The thread of the window shares this with the one of the test."""
        thread = user.GetWindowThreadProcessId(self.handle, None)
        if thread not in self.joined:
            if not user.AttachThreadInput(kernel.GetCurrentThreadId(), thread, True):
                raise failed('the keyboard')
            self.joined.add(thread)
        for key, left in ((SHIFT, 0xA0), (CONTROL, 0xA2), (ALT, 0xA4)):
            self.state[key] = self.state[left] = 0x80 if any(HELD[it] == key for it in self.down) else 0
        user.SetKeyboardState(self.state)

    def strike(self, key, down, letter=0):
        scan = 0 if letter else user.MapVirtualKeyW(key, 0)
        about = 1 | (scan & 0xff) << 16 | (key in EXTENDED) << 24 | (0 if down else 0xC0000000)
        system = ALT in (HELD[it] for it in self.down) and CONTROL not in (HELD[it] for it in self.down)
        about |= system << 29
        kind = (SYSKEYDOWN if down else SYSKEYUP) if system else (KEYDOWN if down else KEYUP)
        if not letter or not down:
            return self.post(kind, key, about)
        # The window must find both at once.
        thread = c.c_void_p(kernel.OpenThread(2, False, user.GetWindowThreadProcessId(self.handle, None)))
        kernel.SuspendThread(thread)
        try:
            self.post(kind, key, about)
            for half in memoryview(chr(letter).encode('utf-16-le')).cast('H'):
                self.post(0x102, half, about)
        finally:
            kernel.ResumeThread(thread)
            kernel.CloseHandle(thread)

    def hold(self, name, down):
        self.down = self.down + [name] if down else [it for it in self.down if it != name]
        self.keys()
        self.strike(HELD[name], down)
        self.settle()

    def press(self, name, *steps):
        letter, held = 0, bool({'control', 'ctrl', 'alt'} & set(self.down))
        if (key := NAMED.get(name)) is None:
            text = LETTERS.get(name, name)
            found = user.VkKeyScanW(w.WCHAR(text)) if len(text) == 1 and ord(text) < 1 << 16 else -1
            key, more = found & 0xff, found >> 8 & 0xff
            if found & 0xffff == 0xffff or more and not held:
                # Windows forgets Shift when it makes the letter of a key that was posted. So this is a
                # key without a meaning, and its letter comes with it.
                key, letter = 0x0E, ord(text)
        if held:
            # A copy in the window is one for all tests, too.
            if name.lower() in 'cvx':
                self.clipboard.take()
        for step in steps or ('press', 'release'):
            self.strike(key, step == 'press', letter)
        self.settle()

    def place(self):
        return self.at[1] << 16 | self.at[0]

    def button(self, number, *steps):
        self.keys()
        if number > 3:
            corner = w.POINT(*self.at)
            user.ClientToScreen(self.handle, c.byref(corner))
            self.post(0x20A, (120 if number == 4 else -120 & 0xffff) << 16 | self.pressed, corner.y << 16 | corner.x)
        else:
            bit = {1: 1, 2: 16, 3: 2}[number]
            for step in steps or ('down', 'up'):
                self.pressed = self.pressed | bit if step == 'down' else self.pressed & ~bit
                self.post({1: 0x201, 2: 0x207, 3: 0x204}[number] + (step == 'up'), self.pressed, self.place())
        self.settle()

    def tell(self, window, *words):
        """What `mac.Screen` asks of its library."""
        kind, *rest = words
        here = w.HWND(int(window))
        if kind == 'size':
            area = w.RECT(0, 0, *map(int, rest))
            user.AdjustWindowRectEx(c.byref(area), user.GetWindowLongW(here, -16), False, user.GetWindowLongW(here, -20))
            user.SetWindowPos(here, None, 0, 0, area.right - area.left, area.bottom - area.top, 4)
        elif kind == 'shape':
            area = w.RECT()
            user.GetClientRect(here, c.byref(area))
            return f'{area.right}x{area.bottom}'
        elif kind == 'move':
            self.at = tuple(int(float(it)) for it in rest)
            self.keys()
            self.post(0x200, self.pressed, self.place())
            self.settle()
        elif kind == 'focus':
            self.pressed = 0
            self.keys()
            user.SetActiveWindow(self.handle)
            user.SetFocus(self.handle)
            self.sent(0x86, 1)
            self.settle()
        elif kind == 'leave':
            self.down = []
            self.keys()
            self.sent(0x86, 0)
            user.SetFocus(None)
        else:
            raise ValueError(kind)
        return ''

    def ask(self, *words):
        return self.tell(self.window, *words)

    def pixels(self):
        """Width, height and four bytes for each point: blue, green, red, nothing."""
        area = w.RECT()
        user.GetClientRect(self.handle, c.byref(area))
        width, height = area.right, area.bottom
        paper, bits = c.c_void_p(gdi.CreateCompatibleDC(None)), c.c_void_p()
        head = c.create_string_buffer(struct.pack('<IiiHH6I', 40, width, -height, 1, 32, *[0] * 6), 44)
        sheet = c.c_void_p(gdi.CreateDIBSection(paper, head, 0, c.byref(bits), None, 0))
        before = c.c_void_p(gdi.SelectObject(paper, sheet))
        # A window that is busy gives none for a moment.
        assert any(user.PrintWindow(self.handle, paper, 1) or time.sleep(.2) for _ in range(20)), 'no picture'
        data = c.string_at(bits, width * height * 4)
        gdi.SelectObject(paper, before)
        gdi.DeleteObject(sheet)
        gdi.DeleteDC(paper)
        return width, height, data

    def shot(self, target):
        width, height, data = self.pixels()
        rows = bytearray()
        for y in range(height):
            line, row = data[y * width * 4:(y + 1) * width * 4], bytearray(width * 3)
            row[0::3], row[1::3], row[2::3] = line[2::4], line[1::4], line[0::4]
            rows += b'\0' + row

        def chunk(kind, body):
            return struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))
        Path(target).write_bytes(b'\x89PNG\r\n\x1a\n' + chunk(b'IHDR', struct.pack('>2I5B', width, height, 8, 2, 0, 0, 0))
                                 + chunk(b'IDAT', zlib.compress(bytes(rows), 1)) + chunk(b'IEND', b''))

    def ink(self, x, y, width, height):
        whole, _, data = self.pixels()
        return sum(value > 150 for at in range(y, y + height) for value in data[(at * whole + x) * 4 + 1:(at * whole + x + width) * 4:4])

    def opened(self):
        """Everything that was to be opened, each after the number of its arguments."""
        for opener in self.openers:
            for what in opener.new():
                self.asked += ['1', what]
        return self.asked

    def codes(self):
        """Eight words of small letters: a Device Code, and what looks like one."""
        found, shape = set(), re.compile(rb'(?<![a-z ])[a-z]{3,9}(?: [a-z]{3,9}){7}(?![a-z ])')
        for part in Handle(self.process()).memory():
            found |= {it.decode() for it in shape.findall(part)}
        return sorted(found)

    def holds(self, text, pid=None):
        return any(text.encode() in part for part in Handle(pid or self.process()).memory())

    def ask_to_close(self):
        self.post(0x10)  # WM_CLOSE

    def copied(self):
        return self.clipboard.get(13).decode('utf-16-le').split('\0')[0].replace('\r\n', '\n').encode()

    def copy_file(self, file):
        """As the Explorer does it."""
        self.clipboard.put((15, struct.pack('<5I', 20, 0, 0, 0, 1) + f'{Path(file)}\0\0'.encode('utf-16-le')))

    def copy(self, content, kind=None):
        if kind is None:
            return self.clipboard.put((13, content.decode().replace('\n', '\r\n').encode('utf-16-le') + b'\0\0'))
        self.clipboard.put((user.RegisterClipboardFormatW({'image/png': 'PNG', 'image/jpeg': 'JFIF'}[kind]), content))


SSH = '''#!python
import os, subprocess, sys
at = sys.argv.index('--')
target, command = sys.argv[at + 1:at + 3]
root = os.environ['TEST_ROOT']
if os.path.exists(f'{root}/cut-{target}'):
    print(f'ssh: connect to host {target}: No route to host', file=sys.stderr)
    sys.exit(255)
with open(f'{root}/links-{target}', 'a') as links:
    print(os.getpid(), file=links)
with open(f'{root}/command-{target}', 'w', newline='') as file:
    file.write(command)
sys.path.insert(0, %(tests)r)
from endpoint import own_environment
from pathlib import Path
other = Path(root)/f'account-{target}'
home, bash = Path(root)/(other.read_text() if other.exists() else target), %(bash)r
env = own_environment(home) | {'HOME': str(home), 'SHELL': bash, 'LANG': 'C.UTF-8'}
env['PATH'] = ';'.join([str(home/'bin'), os.path.dirname(bash), env['PATH']])
sys.exit(subprocess.run([bash, '-c', command], env=env).returncode)
'''


def fake_ssh(folder):
    """`ssh.exe` that runs the command as another account of this test. pip has the program that
    starts a script which is attached to it."""
    from pip._vendor import distlib
    import io
    import zipfile
    starter = (Path(distlib.__file__).parent/'t64.exe').read_bytes()
    script = SSH % {'tests': str(Path(__file__).parent), 'bash': BASH}
    held = io.BytesIO()
    with zipfile.ZipFile(held, 'w') as out:
        out.writestr('__main__.py', script)
    python = Path(sys.executable).with_name('python.exe')
    (folder/'ssh.exe').write_bytes(starter + f'#!"{python}"\n'.encode() + held.getvalue())


def parents():
    """The processes of this computer, by the one that started them."""
    class Entry(c.Structure):
        _fields_ = [('size', w.DWORD), ('a', w.DWORD), ('pid', w.DWORD), ('b', c.c_void_p), ('c', w.DWORD), ('d', w.DWORD),
                    ('parent', w.DWORD), ('e', w.LONG), ('f', w.DWORD), ('name', w.WCHAR * 260)]
    kernel.CreateToolhelp32Snapshot.restype = c.c_void_p
    list_of_all, entry, found = c.c_void_p(kernel.CreateToolhelp32Snapshot(2, 0)), Entry(size=c.sizeof(Entry)), {}
    more = kernel.Process32FirstW(list_of_all, c.byref(entry))
    while more:
        found.setdefault(entry.parent, []).append(entry.pid)
        more = kernel.Process32NextW(list_of_all, c.byref(entry))
    kernel.CloseHandle(list_of_all)
    return found


def everything():
    return [pid for started in parents().values() for pid in started if pid]


def below(pid):
    """The processes that this one started, and theirs."""
    started, found = parents(), [pid]
    for one in found:
        found += [it for it in started.get(one, []) if it not in found]
    return found[1:]


def contacts(pids):
    """The addresses that these processes are connected to with TCP."""
    found, table = set(), c.windll.iphlpapi.GetExtendedTcpTable
    # The length of a row, and where it has the state, the other address and the process.
    for family, length, state, there, owner in ((2, 24, 0, 12, 20), (23, 56, 48, 24, 52)):
        size = w.DWORD(1 << 18)
        room = c.create_string_buffer(size.value)
        if table(room, c.byref(size), False, family, 5, 0):
            continue
        number = lambda at: int.from_bytes(room.raw[at:at + 4], 'little')
        for row in range(4, 4 + number(0) * length, length):
            if number(row + owner) in pids and number(row + state) != 2:  # Not one that only listens.
                found.add(socket.inet_ntop(socket.AF_INET if family == 2 else socket.AF_INET6,
                                           room.raw[row + there:row + there + (4 if family == 2 else 16)]))
    return found


# Writes down what the notification center has, and clicks on the banner when it is told to.
NOTICES = r'''
param($log, $click)
$id = 'com.ottiri.desktop'
[void][Windows.UI.Notifications.ToastNotificationManager,Windows.UI.Notifications,ContentType=WindowsRuntime]
Add-Type -AssemblyName System.Windows.Forms
Add-Type -Namespace W -Name M -MemberDefinition '[DllImport("user32")] public static extern void mouse_event(int a, int b, int c, int d, IntPtr e); [DllImport("user32")] public static extern bool SetCursorPos(int x, int y); [DllImport("user32")] public static extern bool SystemParametersInfo(int a, int b, IntPtr c, int d);'
[void][W.M]::SystemParametersInfo(0x2017, 0, [IntPtr]60, 0)
$history = [Windows.UI.Notifications.ToastNotificationManager]::History
$history.Clear($id)
$known = @{}
function say($what) { [IO.File]::AppendAllText($log, (ConvertTo-Json $what -Compress) + "`n") }
[IO.File]::WriteAllText($log, '')
while ($true) {
    $now = @{}
    foreach ($it in $history.GetHistory($id)) { $now[$it.Tag] = $it.Content.GetXml() }
    foreach ($tag in @($known.Keys)) { if (-not $now.ContainsKey($tag)) { say @{close = $tag}; $known.Remove($tag) } }
    foreach ($tag in $now.Keys) {
        if ($known[$tag] -ne $now[$tag]) {
            $texts = ([xml]$now[$tag]).GetElementsByTagName('text')
            say @{show = $tag; title = $texts[0].InnerText; body = $texts[1].InnerText}
            $known[$tag] = $now[$tag]
        }
    }
    if (Test-Path $click) {
        Remove-Item $click
        $area = [Windows.Forms.Screen]::PrimaryScreen.WorkingArea
        [void][W.M]::SetCursorPos($area.Right - 250, $area.Bottom - 50)
        Start-Sleep -Milliseconds 300
        [W.M]::mouse_event(2, 0, 0, 0, 0); [W.M]::mouse_event(4, 0, 0, 0, 0)
    }
    Start-Sleep -Milliseconds 100
}
'''


def notices(folder, log, click):
    """The watcher of the notifications, on the desktop that shows them."""
    script = folder/'notices.ps1'
    script.write_text(NOTICES, encoding='utf-8-sig')
    shell = r'C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe'
    with (folder/'notices.log').open('wb') as out:
        return on_desktop(r'WinSta0\Default', [shell, '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', *map(str, (script, log, click))],
                          out, dict(os.environ))


def on_own_desktop(name, words, log, environment):
    """Start a program on a new desktop. (process, desktop)"""
    desktop = c.c_void_p(user.CreateDesktopW(name, None, None, 0, 0x10000000, None))
    if not desktop:
        raise failed('a desktop')
    return on_desktop(name, words, log, environment), desktop


def on_desktop(name, words, log, environment):
    class Start(c.Structure):
        _fields_ = [('size', w.DWORD), ('a', w.LPWSTR), ('desktop', w.LPWSTR), ('title', w.LPWSTR), ('b', w.DWORD * 7), ('flags', w.DWORD),
                    ('show', w.WORD), ('c', w.WORD), ('d', c.c_void_p), ('input', c.c_void_p), ('output', c.c_void_p), ('error', c.c_void_p)]

    class Started(c.Structure):
        _fields_ = [('process', c.c_void_p), ('thread', c.c_void_p), ('pid', w.DWORD), ('tid', w.DWORD)]
    import msvcrt
    out = msvcrt.get_osfhandle(log.fileno())
    os.set_handle_inheritable(out, True)
    start, started = Start(size=c.sizeof(Start), desktop=name, flags=0x100, output=out, error=out), Started()
    line = c.create_unicode_buffer(sp.list2cmdline(words))
    block = c.create_unicode_buffer(''.join(f'{key}={value}\0' for key, value in environment.items()) + '\0')
    if not kernel.CreateProcessW(None, line, None, None, True, 0x08000400, block, None, c.byref(start), c.byref(started)):
        raise failed(words[0])
    return Handle(started.pid)


def main(folder, at_once=3):
    waiting = [line.split() for line in (folder/'tests').read_text().splitlines() if line.strip()]
    results, lock = (folder/'results').open('a', newline='\n', buffering=1), threading.Lock()
    here = Path(__file__).resolve().parent
    environment = dict(os.environ) | {'PYTHONUNBUFFERED': '1', 'PYTHONDONTWRITEBYTECODE': '1', 'PYTHONUTF8': '1'}
    environment['PATH'] = ';'.join([environment['APPDATA'] + '\\npm', str(Path(BASH).parent), environment['PATH']])
    relay = here.parents[2]/'services/relay'
    environment |= {'OTTIRI_RELAY_DIR': str(relay), 'WORKERD': str(relay/'node_modules/@cloudflare/workerd-windows-64/bin/workerd.exe')}
    Path('/tmp').mkdir(exist_ok=True)

    def work(waiting):
        while True:
            with lock:
                if not waiting:
                    return
                words = waiting.pop(0)
            name = words.pop(0)
            shots = folder/name
            shots.mkdir(parents=True, exist_ok=True)
            with (shots/'log').open('wb') as log:
                words = [str(shots) if it == 'OUT' else it for it in words]
                program = str(Path(sys.executable).with_name('python.exe'))
                process, desktop = on_own_desktop(f'ottiri-{os.getpid()}-{name}'[:60], [program, str(here/f'{words[0]}.py'), *words[1:]], log, environment)
                late = not process.ended(560)
                if late:
                    process.send(signal.SIGKILL)
                    process.ended(5)
            code = w.DWORD()
            kernel.GetExitCodeProcess(process.handle, c.byref(code))
            user.CloseDesktop(desktop)
            results.write(f'{"FAIL" if late or code.value else "ok"} {name}\n')
    # The notifications of all windows are in one place here: a test that reads them has to be alone.
    alone = [words for words in waiting if words[0] in ('attention', 'notices')]
    others = [words for words in waiting if words not in alone]
    work(alone)
    workers = [threading.Thread(target=work, args=(others,)) for _ in range(at_once)]
    for worker in workers:
        worker.start()
    for worker in workers:
        worker.join()
    # What a failed test left behind. All of them run below this folder.
    for pid in everything():
        with contextlib.suppress(OSError):
            if Path('C:/tmp') in Handle(pid).program().parents:
                Handle(pid).send(signal.SIGKILL)
    results.write('done\n')


if __name__ == '__main__':
    main(Path(sys.argv[1]))
