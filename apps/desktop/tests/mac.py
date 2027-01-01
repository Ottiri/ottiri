"""The window of the tests on a Mac. It takes the commands of `xdotool`, so a test is the same on both
systems: `ctrl` is the key for shortcuts (Cmd there), `control` the Ctrl key itself."""
import base64
import contextlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess as sp
import time

SHIFT, CONTROL, OPTION, COMMAND = 1 << 17, 1 << 18, 1 << 19, 1 << 20
# The flag, and the number of the key on the left.
HELD = {'shift': (SHIFT | 2, 56), 'control': (CONTROL | 1, 59), 'alt': (OPTION | 0x20, 58), 'ctrl': (COMMAND | 8, 55)}
CODES = {letter: code for code, letter in enumerate('asdfhgzxcv\0bqweryt123465=97-80]ou[ip\0lj\'k;\\,/nm.')}
NAMED = {'Return': ('\r', 36), 'Tab': ('\t', 48), 'space': (' ', 49), 'BackSpace': ('\x7f', 51), 'Escape': ('\x1b', 53),
         'Home': ('\uf729', 115), 'Page_Up': ('\uf72c', 116), 'Prior': ('\uf72c', 116), 'Delete': ('\uf728', 117),
         'End': ('\uf72b', 119), 'Page_Down': ('\uf72d', 121), 'Next': ('\uf72d', 121), 'Left': ('\uf702', 123),
         'Right': ('\uf703', 124), 'Down': ('\uf701', 125), 'Up': ('\uf700', 126), 'plus': ('+', 24), 'minus': ('-', 27),
         'comma': (',', 43), 'slash': ('/', 44), 'at': ('@', 37)}
COMMANDS = {'mousemove', 'mousedown', 'mouseup', 'click', 'key', 'keydown', 'keyup', 'type', 'sleep', 'windowsize',
            'windowfocus', 'windowraise', 'search'}


def pack(text):
    return base64.b64encode(text if isinstance(text, bytes) else text.encode()).decode()


def driver(folder):
    """The library that takes the commands inside of the window."""
    source, made = Path(__file__).with_name('mac_window.m'), folder/'drive.dylib'
    sp.run(['clang', '-O2', '-Wall', '-Wno-deprecated-declarations', '-fobjc-arc', '-dynamiclib', '-framework', 'Cocoa',
            '-framework', 'QuartzCore', '-framework', 'UserNotifications', '-o', made, source], check=True)
    return made


class Handle:
    """A process of the tests. The Host is started by the window and is no child of the test."""

    def __init__(self, pid):
        self.pid = pid

    def send(self, number):
        os.kill(self.pid, number)

    def ended(self, wait):
        until = time.monotonic() + wait
        while True:
            state = sp.run(['ps', '-o', 'state=', '-p', str(self.pid)], capture_output=True, text=True).stdout.strip()
            if not state or state.startswith('Z'):
                return True
            if time.monotonic() > until:
                return False
            time.sleep(.05)

    def close(self):
        pass


class Screen:
    """What the tests of Linux have in Xvfb, `xdotool` and `xclip`."""

    def __init__(self, tmp):
        self.folder, self.library, self.links, self.down = tmp/'drive', driver(tmp), {}, []
        self.window = None  # The one that has the keyboard and the mouse, by its process.
        self.folder.mkdir()

    def env(self):
        """The library takes it away again from what a window starts."""
        return {'DYLD_INSERT_LIBRARIES': str(self.library), 'OTTIRI_DRIVE': str(self.folder)}

    def tell(self, window, *words):
        if window not in self.links:
            link = socket.socket(socket.AF_UNIX)
            link.settimeout(30)
            link.connect(str(self.folder/window))
            self.links[window] = link.makefile('rwb')
            link.close()
        self.links[window].write((' '.join(map(str, words)) + '\n').encode())
        self.links[window].flush()
        answer = self.links[window].readline()
        if not answer:
            raise RuntimeError(f'the window ended at: {words[0]}')
        return answer.decode()[:-1]

    def ask(self, *words, window=None):
        window = window or self.window
        # An update starts the new program in the same process. It takes a moment to answer.
        until = time.monotonic() + 15
        while True:
            try:
                return self.tell(window, *words)
            except OSError:
                self.links.pop(window, None)
                if time.monotonic() > until or Handle(int(window)).ended(0):
                    raise
                time.sleep(.05)

    def do(self, *words):
        answer = self.ask(*words)
        assert not answer, f'{words[0]}: {answer}'

    def windows(self):
        found = []
        for file in sorted(self.folder.iterdir(), key=lambda file: file.stat().st_ctime):
            try:
                if self.tell(file.name, 'window'):
                    found.append(file.name)
            except (OSError, RuntimeError):
                self.links.pop(file.name, None)
                if Handle(int(file.name)).ended(.01):
                    file.unlink(missing_ok=True)
        return found

    def hold(self, name, down):
        self.down = self.down + [name] if down else [it for it in self.down if it != name]
        flags = 0
        for it in self.down:
            flags |= HELD[it][0]
        self.do('hold', flags, HELD[name][1])

    def press(self, name, *steps):
        text, code = NAMED.get(name) or (name, CODES.get(name.lower(), 0xff))
        plain = text
        if 'shift' in self.down:
            text = '\x19' if name == 'Tab' else text.upper()
            plain = text
        if 'control' in self.down and text.isalpha() and len(text) == 1:
            text = chr(ord(text.upper()) - 64)
        for step in steps or ('press', 'release'):
            self.do(step, pack(text), pack(plain), code)

    def key(self, words):
        *held, name = words.split('+') if words != '+' else ['+']
        for it in held:
            self.hold(it, True)
        self.press(name)
        for it in reversed(held):
            self.hold(it, False)

    def button(self, number, *steps):
        if number > 3:
            return self.do('wheel', 3 if number == 4 else -3)
        for step in steps or ('down', 'up'):
            self.do(step, number)

    def xd(self, *words):
        words = list(map(str, words))
        while words:
            command, options = words.pop(0), {}
            while words and words[0].startswith('--'):
                option = words.pop(0)
                if option == '--':
                    break
                if option in ('--repeat', '--delay'):
                    options[option] = int(words.pop(0))
            if command == 'type':
                for letter in ''.join(words):
                    self.press({'\n': 'Return', '\t': 'Tab', ' ': 'space'}.get(letter, letter))
                    time.sleep(options.get('--delay', 0) / 1000)
                return
            given = []
            while words and words[0] not in COMMANDS:
                given.append(words.pop(0))
            if command == 'sleep':
                time.sleep(float(given[0]))
            elif command == 'mousemove':
                self.do('move', *given[-2:])
            elif command in ('mousedown', 'mouseup'):
                self.button(int(given[0]), command[5:])
            elif command == 'click':
                for _ in range(options.get('--repeat', 1)):
                    self.button(int(given[0]))
                    time.sleep(options.get('--delay', 0) / 1000)
            elif command == 'key':
                for one in given:
                    self.key(one)
                    time.sleep(.01)
            elif command in ('keydown', 'keyup'):
                for one in given:
                    if one in HELD:
                        self.hold(one, command == 'keydown')
                    else:
                        self.press(one, 'press' if command == 'keydown' else 'release')
            elif command == 'windowsize':
                self.tell(given[0], 'size', *given[1:])
            elif command == 'getwindowgeometry':
                return self.tell(given[0], 'shape')
            elif command in ('windowfocus', 'windowraise'):
                if self.window != given[0]:
                    with contextlib.suppress(OSError, RuntimeError, KeyError):
                        if self.window:
                            self.tell(self.window, 'leave')
                    self.window, self.down = given[0], []
                self.do('focus')
            else:
                raise ValueError(f'xdotool {command} is not known on a Mac')

    def shot(self, target):
        self.do('shot', pack(str(target)))

    def ink(self, *area):
        return int(self.ask('ink', *area))

    def codes(self):
        return self.ask('codes').split('|')

    def spoken(self):
        """What a screen reader learns about the window: role, name, text, place, start and length of the selection."""
        return json.loads(base64.b64decode(self.ask('spoken')))

    def holds(self, text, pid=None):
        return bool(self.ask('holds', pack(bytes(255 - byte for byte in text.encode())), window=pid and str(pid)))

    def ask_to_close(self):
        self.do('close')

    def copied(self):
        return base64.b64decode(self.ask('clipboard'))

    def copy(self, content, kind='public.utf8-plain-text'):
        self.do('copy', kind, pack(content))
