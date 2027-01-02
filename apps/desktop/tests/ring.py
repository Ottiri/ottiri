"""Two profiles of this computer form a Ring through their windows, on a Relay in
local workerd. Needs `WORKERD` and `OTTIRI_RELAY_DIR` (the built services/relay)."""
import argparse
import base64
import contextlib
import hashlib
import json
import os
from pathlib import Path
import re
import select
import shutil
import signal
import socket
import subprocess as sp
import sys
import tempfile
import threading
import time
import urllib.request
from http.server import ThreadingHTTPServer
from types import SimpleNamespace

from access import allow_tools, call
from agents import YES, Model, configure, reported
from pair import state_of, stop, wait_for
from projects import BY_PROJECT, chosen, known, place, write
from endpoint import WINDOWS
from settings import build, go_back, offer, runs, update
from window import menu
from workspace import (fake_ssh, cell, ACCESS, ARTIFACTS, HERE, MAC, SSH, Desk, add_ssh, device_menu, folders, gone, is_picture, links, picture,
                       keeps, repositories, second_host, silent)


WORDS = set((Path(__file__).parents[3]/'crates/protocol/src/ring/device_code/words-v1.txt').read_text().split())

LOOPBACK = '0100007F'
PHONE = QR = None
DELAY = 20


class Relay:
    """The Relay in local workerd, behind TLS and with a delay like a Relay elsewhere (`DELAY`
    ms each way), or `plain`."""
    def __init__(self, tmp, plain=False, **settings):
        self.tmp, self.process, self.front, self.settings = tmp, None, None, settings
        (tmp/'relay-data').mkdir()
        # workerd gets the listening socket itself, so the port stays ours across a restart.
        self.listener = socket.create_server(('127.0.0.1', 0))
        self.port = self.listener.getsockname()[1]
        self.url, self.trust = f'ws://127.0.0.1:{self.port}', '1'
        if not plain:
            self.cover()
        self.start()

    def cover(self):
        keys, = folders(self.tmp, 'relay-keys')

        def openssl(*args):
            sp.run(['openssl', *map(str, args)], cwd=keys, check=True, capture_output=True)
        curve = ('-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1', '-nodes')
        openssl('req', '-x509', *curve, '-keyout', 'ca.key', '-out', 'ca.pem', '-days', 2, '-subj', '/CN=Test CA')
        openssl('req', *curve, '-keyout', 'relay.key', '-out', 'relay.csr', '-subj', '/CN=localhost')
        (keys/'ext').write_text('subjectAltName=DNS:localhost,IP:127.0.0.1\nbasicConstraints=CA:FALSE\n')
        openssl('x509', '-req', '-in', 'relay.csr', '-CA', 'ca.pem', '-CAkey', 'ca.key', '-CAcreateserial', '-days', 2,
                '-extfile', 'ext', '-out', 'relay.pem')
        openssl('x509', '-in', 'ca.pem', '-outform', 'der', '-out', 'ca.der')
        with socket.create_server(('127.0.0.1', 0)) as outside:
            port, number = outside.getsockname()[1], outside.fileno()
            if WINDOWS:  # No program gets a socket from another one there.
                outside.close()
            # Windows asks ::1 first, where nothing listens, and takes two seconds for that each time.
            self.url, self.trust = f'wss://{"127.0.0.1" if WINDOWS else "localhost"}:{port}', str(keys/'ca.der')
            self.front = sp.Popen([sys.executable, '-B', Path(__file__).with_name('tls_front.py'), str(port if WINDOWS else number),
                                   keys/'relay.pem', keys/'relay.key', str(self.port), str(DELAY), self.tmp/'count'],
                                  pass_fds=[] if WINDOWS else [number], stdout=(self.tmp/'front.log').open('wb'), stderr=sp.STDOUT)

    def start(self):
        number = self.listener.fileno()
        if WINDOWS:
            self.listener.close()
        place = f'--socket-addr=http=127.0.0.1:{self.port}' if WINDOWS else f'--socket-fd=http={number}'
        self.process = sp.Popen([os.environ['WORKERD'], 'serve', 'workerd/config.capnp', place,
                                 f'--directory-path=disk={self.tmp/"relay-data"}'], pass_fds=[] if WINDOWS else [number],
                                env=os.environ | {'RELAY_ORIGIN': self.url} | self.settings,
                                cwd=os.environ['OTTIRI_RELAY_DIR'], stdout=(self.tmp/'relay.log').open('ab'), stderr=sp.STDOUT)

        def healthy():
            try:
                return urllib.request.urlopen(f'http://127.0.0.1:{self.port}/healthz', timeout=1).status == 200
            except OSError:
                return False
        wait_for(healthy, 'Relay', self.process)

    def stop(self):
        stop(self.process)

    def slow(self, bits):
        """The line of every device carries so many bits per second. 0: as fast as it can."""
        (self.tmp/'rate').write_text(str(bits))

    def count(self):
        time.sleep(1)
        return int((self.tmp/'count').read_text())

    def close(self):
        self.stop()
        if self.front:
            assert self.front.poll() is None, (self.tmp/'front.log').read_text()
            stop(self.front)


class Machine(Desk):
    def __init__(self, relay, *args):
        super().__init__(*args)
        self.env['OTTIRI_LOCAL_RELAY'] = relay.trust
        self.used = set()
        if self.shots:
            self.shots.mkdir(parents=True, exist_ok=True)

    def ring(self):
        """Open Settings on its page Computers."""
        self.click(1238, 34)

    def start(self, relay, join):
        self.click(1016, 192)
        # A message above moves the page by a line. These places are right with and without it.
        self.xd('mousemove', 800, 373, 'click', 1, 'key', 'ctrl+a')
        self.xd('type', '--delay', 8, '--', relay)
        self.click(732 if join else 581, 327)

    def halt(self):
        """Stop the window, then the Host."""
        stop(self.window)
        self.signal_host(signal.SIGTERM)
        # A Host first ends its attempt to reach a silent Relay: 18 s at most.
        assert self.host_ended(25), 'the Host does not stop'

    def words(self):
        """The Device Code on the screen, read from the window's own memory: nothing else holds it."""
        def fits(words):
            # A piece of the word list itself is in order.
            if WORDS.issuperset(words.split()) and words not in self.used and words.split() != sorted(words.split()):
                self.used.add(words)
                return True

        def find():
            if MAC or WINDOWS:
                return next(filter(fits, self.display.codes()), None)
            with open(f'/proc/{self.window.pid}/maps') as maps, open(f'/proc/{self.window.pid}/mem', 'rb', 0) as memory:
                for line in maps:
                    span, rights = line.split()[:2]
                    if not rights.startswith('rw') or '[v' in line:
                        continue
                    first, last = (int(part, 16) for part in span.split('-'))
                    try:
                        memory.seek(first)
                        body = memory.read(last - first)
                    except (OSError, ValueError, OverflowError):
                        continue
                    for found in re.findall(rb'(?<![a-z ])[a-z]{3,9}(?: [a-z]{3,9}){7}(?![a-z ])', body):
                        if fits(words := found.decode()):
                            return words
            return None
        return wait_for(find, 'eight words', self.window)

    def approve(self, words):
        self.click(1016, 192)
        self.click(760, 327)
        self.xd('key', 'ctrl+a')
        self.xd('type', '--delay', 8, '--', words)
        self.xd('key', 'Return')

    def members(self):
        """The members this profile's Host knows."""
        try:
            token = json.loads((state_of(self.profile/'home')/'daemon/ring/roster.json').read_text())
        except (FileNotFoundError, PermissionError):  # Windows refuses it while the Host replaces the file.
            return 0
        body = token['rosters'][-1].split('.')[1]
        return len(json.loads(base64.urlsafe_b64decode(body + '=' * (-len(body) % 4)))['members'])

    def contacts(self):
        """Every address the window and its Host are connected to now."""
        mine = set()
        with contextlib.suppress(OSError, ValueError, IndexError, AttributeError):
            host = int((state_of(self.profile/'home')/'run/daemon.endpoint').read_bytes().splitlines()[0])
            if WINDOWS:
                return {LOOPBACK if end in ('127.0.0.1', '::1') else end for end in self.mac.contacts({self.window.pid, host})}
            if MAC:
                listed = sp.run(['lsof', '-nP', '-a', '-i', '-p', f'{self.window.pid},{host}', '-Fn'], capture_output=True, text=True).stdout
                ends = [line.split('->')[1].rsplit(':', 1)[0] for line in listed.splitlines() if '->' in line]
                mine |= {LOOPBACK if end == '127.0.0.1' else end for end in ends}
            for pid in () if MAC else (self.window.pid, host):
                for item in Path(f'/proc/{pid}/fd').iterdir():
                    with contextlib.suppress(FileNotFoundError):
                        mine.add(os.readlink(item).removeprefix('socket:[').removesuffix(']'))
        if MAC or WINDOWS:
            return mine
        found = set()
        for kind in ('tcp', 'tcp6', 'udp', 'udp6'):
            for line in Path(f'/proc/net/{kind}').read_text().splitlines()[1:]:
                part = line.split()
                if part[9] in mine:
                    found.add(part[2].split(':')[0])
        return found


@contextlib.contextmanager
def watched(machines):
    """Collect every address that windows and Hosts are seen connected to, ten times a second."""
    seen, end = set(), threading.Event()

    def look():
        while not end.wait(.1):
            for machine in list(machines):
                seen.update(machine.contacts())
    thread = threading.Thread(target=look)
    thread.start()
    try:
        yield seen
    finally:
        end.set()
        thread.join()


def over_ssh(tmp, *machines):
    """Let the first computer reach the others with `ssh NAME`; each name is an account."""
    first, *others = machines
    tools, = folders(tmp, 'tools')
    fake_ssh(first, tools)
    for other in others:
        other.profile = other.tmp/'.ottiri-local'
        other.command[-1] = str(other.profile)
        (other.tmp/'bin').mkdir()
        (other.tmp/'bin/ottirid').write_text(f'#!/bin/sh\nexec {other.daemon} "$@"\n')
        (other.tmp/'bin/ottirid').chmod(0o700)
    first.env['TEST_ROOT'] = str(tmp)


def leads(tmp, name, account):
    """From now on `ssh NAME` reaches this account."""
    if WINDOWS:
        (tmp/f'account-{name}').write_text(account)
    else:
        (tmp/'tools/ssh').write_text(SSH if name == account else SSH.replace('exec env', f'set -- "$1" {account} "$3"\nexec env'))


def form(one, two, relay):
    """Both machines in one Ring, windows open on the Terminals view."""
    for machine in (one, two):
        machine.open()
    one.ring()
    one.start(relay.url, join=False)
    wait_for(lambda: one.members() == 2, 'new Ring', one.window)
    two.ring()
    two.start(relay.url, join=True)
    one.approve(two.words())
    wait_for(lambda: one.members() == two.members() == 4, 'both computers in the Ring', one.window, two.window)
    # Until the list is back, Escape leads there and does not close Settings.
    time.sleep(1.5)
    for machine in (one, two):
        machine.xd('key', 'Escape')
    time.sleep(2)


def answers(desk, name):
    """How many answers a program gets to one question to its terminal."""
    file = desk.tmp/name
    # Raw mode, so that every byte arrives, also one that comes late.
    desk.submit(f"stty raw -echo min 0 time 15; printf '\\033[6n'; cat > {file}.part; stty sane; mv {file}.part {file}")
    wait_for(file.exists, 'end of the question', desk.window)
    return file.read_bytes().count(b'R')


def hosts(tmp, viewer, daemon, shots):
    """Sessions on the Ring's other computer."""
    relay = Relay(tmp)
    machines = []
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two = machines
        work, own = folders(two.tmp, 'riverbank', 'beacon')
        # `one` also reaches the other computer over SSH, later.
        over_ssh(tmp, one, two)
        one.opened = links(one, one.tmp)
        form(one, two, relay)
        one.shot('h1-tree')
        pid = one.create_on(1, work)
        assert below(pid, two.host_pid()), 'the shell runs on the wrong Host'
        one.shot('h2-session')
        one.submit('i=0; while [ $i -lt 20000 ]; do i=$((i+1)); echo "line $i"; done; stty size > size')
        wait_for(lambda: (work/'size').exists() and (work/'size').read_text(), 'output and size', one.window)
        rows, cols = map(int, (work/'size').read_text().split())
        assert rows > 30 and cols > 90, (rows, cols)
        assert answers(one, 'answers-1') == 1
        print(f'PASS: a session on the other computer: input, output, {cols}x{rows}, one answer to a query')

        opened = one.opened
        one.submit(f'"$BROWSER" https://e.test/from-the-other; echo > {work}/asked')
        wait_for(lambda: opened() == ['1', 'https://e.test/from-the-other'], 'the link here', one.window)
        picture(one, 'shot.png')
        one.xd('type', '--delay', 8, '--', 'cp ')
        one.xd('key', 'ctrl+v', 'sleep', '2')
        one.submit('pasted.png')
        wait_for((work/'pasted.png').exists, 'the image on the other computer', one.window)
        assert is_picture(work/'pasted.png')
        print('PASS: links from the other computer open here; a pasted image is saved there')

        # A file there that the text names, outside the project.
        (two.tmp/'outside.txt').write_text('from the other computer')
        one.submit(f'clear; echo see {two.tmp}/outside.txt')
        time.sleep(1)
        one.xd('mousemove', *cell(8, 0), 'keydown', 'ctrl', 'sleep', '.1', 'click', 1, 'sleep', '.1', 'keyup', 'ctrl')
        wait_for(lambda: len(opened()) == 4, 'the file here', one.window)
        copied = Path(opened()[-1])
        assert copied.is_relative_to(one.profile) and copied.read_text() == 'from the other computer', copied
        print('PASS: a file that a session on the other computer names opens here')

        # The same session in the window of the computer it runs on.
        two.click(150, 190)
        time.sleep(1)
        assert two.shell() == (work, pid)
        two.shot('h1-same')
        assert answers(two, 'answers-2') == 1
        print('PASS: both windows show the same shell; still one answer')

        silent(one, relay.front.pid, work)
        silent(one, two.host_pid(), work, typing=True)
        keeps(one, relay.front.pid, work)

        relay.stop()
        time.sleep(2)
        one.xd('type', '--delay', 8, '--', 'touch must-not-arrive')
        one.xd('key', 'Return')
        time.sleep(6)
        one.shot('h3-relay-gone')
        relay.start()
        two.submit('echo while-you-were-away')
        wait_for(lambda: back(one, work, pid), 'the same shell after the Relay returned', one.window)
        time.sleep(1)
        one.shot('h4-relay-back')
        assert not (work/'must-not-arrive').exists(), 'typed text arrived later'
        print('PASS: the Relay stops and returns; same shell, nothing typed late')

        add_ssh(one, 'two')
        store = one.profile/'xdg/data/ring/ring.json'
        # Which saved SSH Host is which member. Only then the two entries become one.
        wait_for(lambda: json.loads(store.read_text()).get('hostMembers'), 'the SSH Host recognized', one.window)
        time.sleep(1.5)
        one.shot('h5-ssh-and-ring')
        one.xd('key', 'Escape')
        one.shot('h6-one-entry')
        assert one.shell() == (work, pid)
        assert one.members() == two.members() == 4, 'recognizing a Host changed the Ring'
        print('PASS: a Host known by SSH and in the Ring is one entry with the same shell')

        two.ring()
        device_menu(two, 0, 2, danger=True)
        two.xd('key', 'Tab', 'Return')
        wait_for(lambda: two.members() == 0, 'the Host has left', two.window)
        time.sleep(3)
        assert one.shell() == (work, pid), 'SSH must outlive the Ring'
        one.shot('h7-left')
        assert not gone(pid), 'leaving the Ring ended a session'
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
            machine.close()
        relay.close()


def projects(tmp, viewer, daemon, shots):
    """What one device says about Projects reaches the others, also a Host that was off."""
    relay = Relay(tmp)
    machines = []
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two = machines
        work, = folders(two.tmp, 'work')
        form(one, two, relay)
        pid = one.create_on(1, work)

        def named(desk, name):
            return any(it.get('name') == name for it in known(desk).values())

        one.click(*BY_PROJECT)
        menu(one, *place('hr'), 2)
        write(one, 'Planning', 'Return')
        wait_for(lambda: named(one, 'Planning') and chosen(two) == ['Planning'], 'the Project on both Hosts', one.window)
        two.click(*BY_PROJECT)
        one.shot('p1-moved')
        two.shot('p1-moved')
        print('PASS: a session on the other computer gets a new Project, and both Hosts know its name')

        stop(two.window)
        two.signal_host(15)
        assert two.host_ended(10)
        time.sleep(1)
        menu(one, *place('h'), 1)
        write(one, 'Voyage', 'Return')
        wait_for(lambda: named(one, 'Voyage'), 'the new name here', one.window)
        one.shot('p2-renamed')
        assert named(two, 'Planning') and not named(two, 'Voyage')
        two.open()
        wait_for(lambda: chosen(two) == ['Voyage'], 'the new name on the Host that was off', two.window)
        time.sleep(1)
        two.shot('p3-back')
        print('PASS: a Host that was off gets the new name when it is back')

        # The other way round.
        menu(two, *place('h'), 1)
        write(two, 'Harbour', 'Return')
        wait_for(lambda: named(one, 'Harbour'), 'the name from the other computer', two.window)
        one.shot('p4-from-two')
        print('PASS: and the other way round')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
            machine.close()
        relay.close()


def aliases(tmp, viewer, daemon, shots):
    """The same computer by SSH and in the Ring, while the SSH entry comes, goes and changes."""
    relay = Relay(tmp)
    machines = []
    second = None
    try:
        for name in ('one', 'two', 'three'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two, three = machines
        own, = folders(one.tmp, 'own')
        work, = folders(two.tmp, 'riverbank')
        elsewhere, = folders(three.tmp, 'beacon')
        over_ssh(tmp, one, two, three)
        three.open()
        three.create(elsewhere)
        third = three.shell()[1]
        form(one, two, relay)
        local = one.create_on(0, own)
        pid = one.create_on(1, work)
        store = one.profile/'xdg/data/ring/ring.json'

        def next_shell(desk):
            desk.xd('key', 'ctrl+Next', 'sleep', 1)
            return desk.shell()[1]

        # A second window saves the SSH entry; the first one owns the Ring connection.
        # On Windows the windows of all computers of this test stand on one desktop.
        owner, known = one.window, one.windows()
        before = [one.display.window] if WINDOWS else known
        second = sp.Popen(one.command, env=one.env, cwd=one.tmp, start_new_session=True)
        new = wait_for(lambda: [win for win in one.windows() if win not in known], 'second window', second)[0]
        one.xd('windowsize', '--sync', new, 1440, 900, 'windowraise', new, 'windowfocus', '--sync', new)
        time.sleep(3)
        add_ssh(one, 'two')
        wait_for(lambda: json.loads(store.read_text()).get('hostMembers'), 'the SSH Host recognized', second)
        time.sleep(4)
        one.shot('l1-saved')
        one.xd('key', 'Escape')
        one.shot('l2-second-window')
        one.window = second
        around = [next_shell(one) for _ in range(4)]
        assert sorted(around[:2]) == sorted([local, pid]) and around[:2] == around[2:], (around, local, pid)
        for win in before:
            one.xd('windowraise', win, 'windowfocus', '--sync', win)
        one.window = owner
        time.sleep(1)
        one.shot('l3-first-window')
        around = [next_shell(one) for _ in range(4)]
        assert sorted(around[:2]) == sorted([local, pid]) and around[:2] == around[2:], (around, local, pid)
        print('PASS: an SSH Host saved in one window is one entry in both')

        # The same address leads to another computer after a restart.
        stop(second)
        stop(owner)
        leads(tmp, 'two', 'three')
        one.open()
        time.sleep(6)
        one.shot('l4-other-computer')
        one.click(150, 190)
        around = {next_shell(one) for _ in range(3)}
        assert around == {local, pid, third}, (around, local, pid, third)
        assert one.members() == two.members() == 4, 'the Ring changed'
        print('PASS: an address that leads to another computer hides nothing; the Ring is unchanged')

        # Back to the first one, then the entry goes while its session is open.
        stop(one.window)
        leads(tmp, 'two', 'two')
        one.open()
        time.sleep(6)
        one.click(150, 190)
        while one.shell()[1] != pid:
            one.xd('key', 'ctrl+Next', 'sleep', 1)
        one.click(1210, 34)
        time.sleep(1)
        one.shot('l5-before-remove')
        one.xd('mousemove', 607, 299, 'sleep', 1)
        one.shot('l5-label')
        device_menu(one, 1, 2, danger=True)
        one.shot('l6-asked')
        one.xd('key', 'Tab', 'Return', 'sleep', 1, 'key', 'Escape', 'sleep', 5)
        one.shot('l7-removed')
        assert json.loads((one.profile/'xdg/config/hosts.json').read_text()) == [], 'the entry is still saved'
        assert one.shell() == (work, pid)
        print('PASS: the open session stays when its SSH entry is removed')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
        stop(second)
        for machine in machines:
            machine.close()
        relay.close()


def agents(tmp, viewer, daemon, shots):
    """A real agent on the Ring's other computer, answered from this one, in both windows."""
    relay = Relay(tmp)
    machines = []
    second = None
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two = machines
        project, = folders(two.tmp, 'riverbank')
        two.env |= configure(two.tmp/'home', project, server.server_port)
        two.command.insert(1, '--user-shell-env')
        form(one, two, relay)

        def info():
            return reported(two)[0]

        def ask(file):
            one.xd('key', 'ctrl+3', 'sleep', '.5')
            one.submit(f'please touch {file}')
            wait_for(lambda: f'touch {file}' in (info().get('permissionPrompt') or {}).get('text', ''),
                     f'prompt for {file}', one.window)
            one.xd('key', 'ctrl+2', 'sleep', '1.5')

        one.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'shift+Tab', 'space', 'sleep', '.3', 'key', 'ctrl+a')
        one.xd('type', '--delay', 8, '--', project)
        one.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: reported(two), 'agent on the other computer', one.window)
        time.sleep(5)
        ask('from-the-inbox')
        one.shot('a1-inbox')
        assert not (project/'from-the-inbox').exists()
        one.click(*YES)
        wait_for((project/'from-the-inbox').exists, 'the approved command', one.window)
        wait_for(lambda: info().get('agentStatus') == 'finished', 'finished', one.window)
        one.xd('key', 'ctrl+1', 'sleep', '1')
        one.shot('a2-board')
        print('PASS: an agent on the other computer; its prompt answered in this Inbox')

        def talk(text, *windows):
            one.submit(text)
            wait_for(lambda: sum(text in prompt for prompt in Model.prompts) == 1, f'"{text}" arrives', *windows)
            wait_for(lambda: info().get('agentStatus') == 'finished', 'its answer', *windows)
            time.sleep(1.5)
            assert sum(text in prompt for prompt in Model.prompts) == 1, 'typed twice'

        one.xd('key', 'ctrl+3', 'sleep', '.5', 'key', 'ctrl+shift+m', 'sleep', '1.5')
        talk('said over the Ring', one.window)
        one.shot('a2-conversation')
        print('PASS: its Conversation is read and answered over the Ring')

        # A second window of the same profile. The first one keeps the Ring's connection.
        ask('from-the-second')
        first = one.windows()
        second = sp.Popen(one.command, env=one.env, cwd=one.tmp, start_new_session=True)
        new = wait_for(lambda: [win for win in one.windows() if win not in first], 'second window', second)[0]
        one.xd('windowsize', '--sync', new, 1440, 900, 'windowraise', new, 'windowfocus', '--sync', new)
        time.sleep(4)
        one.shot('a3-second-window')
        one.xd('key', 'ctrl+2', 'sleep', '1.5')
        one.shot('a4-second-inbox')
        one.click(*YES)
        wait_for((project/'from-the-second').exists, 'the command approved in the second window', second)
        one.ring()
        one.shot('a5-second-ring')
        one.xd('key', 'Escape')
        print('PASS: a second window without the connection shows and answers the same')

        # Both windows show the Conversation. The second one reaches it through the first.
        wait_for(lambda: info().get('agentStatus') == 'finished', 'finished', second)
        one.xd('key', 'ctrl+3', 'sleep', '2')
        one.shot('a5-second-conversation')
        talk('said by the second window', second)
        one.shot('a5-second-answered')
        print('PASS: a second window without the connection reads and answers the Conversation')

        # The window that holds the connection dies. The second one takes over.
        wait_for(lambda: info().get('agentStatus') == 'finished', 'finished', second)
        os.kill(one.window.pid, signal.SIGKILL)
        one.window.wait()
        # Its Host is away for a moment. What is typed at once goes nowhere else.
        typed = 'typed while the connection moved to this window'
        one.xd('type', '--delay', 60, '--', typed)
        one.shot('a6-typed')
        file = one.profile/'xdg/config/conversations.json'
        kept = lambda: next(iter(json.loads(file.read_text())), {})
        wait_for(lambda: kept().get('draft') == typed, 'the whole draft', second)
        time.sleep(5)
        one.shot('a6-taken-over')
        assert kept()['chosen'] and kept()['draft'] == typed, kept()
        # Only a Conversation that is still shown sends it.
        one.xd('key', 'ctrl+a')
        talk('said after the takeover', second)
        assert not any(typed in prompt for prompt in Model.prompts)
        wait_for(lambda: not kept().get('draft'), 'the draft was sent', second)
        one.shot('a6-conversation')
        # Back in the Terminal: the prompt is answered there.
        one.xd('key', 'ctrl+shift+m', 'sleep', '.6')
        one.submit('please touch after-takeover')
        wait_for(lambda: 'touch after-takeover' in (info().get('permissionPrompt') or {}).get('text', ''),
                 'the prompt after the takeover', second)
        one.xd('key', 'Return')
        wait_for((project/'after-takeover').exists, 'the command after the takeover', second)
        print('PASS: the second window takes over the connection; same agent session')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
        stop(second)
        for machine in machines:
            machine.close()
        server.shutdown()
        relay.close()


# The first row of the panel with the Artifacts.
ROW = 1100, 174
# In the bar over the terminal, while a page is on its way.
CANCEL = 760, 142


def artifacts(tmp, viewer, daemon, shots):
    """A page that an agent makes on the other computer, opened and answered on this one."""
    # They import this module.
    from artifacts import PUBLISH, Page, click_link
    from links import Opened
    relay = Relay(tmp)
    machines = []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two = machines
        project, = folders(two.tmp, 'riverbank')
        page = Path(two.tmp)/'page.html'
        # Bigger than one message of the Relay, also compressed.
        page.write_text('<h1>From two</h1><!--' + base64.b64encode(os.urandom(900_000)).decode() + '-->')
        Model.answers = {'after a tool': 'Here it is: {link}'}
        Model.commands = {'make a page': (PUBLISH, {'path': str(page), 'title': 'Two'})}
        two.env |= configure(two.tmp/'home', project, server.server_port) | {'ENABLE_TOOL_SEARCH': 'false'}
        settings = two.tmp/'home/.claude/settings.json'
        kept = json.loads(settings.read_text())
        kept['permissions']['allow'] = ['mcp__ottiri']
        settings.write_text(json.dumps(kept))
        two.command.insert(1, '--user-shell-env')
        opened = Opened(one, one.tmp)
        form(one, two, relay)
        one.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'shift+Tab', 'space', 'sleep', '.3', 'key', 'ctrl+a')
        one.xd('type', '--delay', 8, '--', project)
        one.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: reported(two), 'agent on the other computer', one.window)
        info = lambda: reported(two)[0]
        time.sleep(6)
        one.submit('make a page')
        wait_for(lambda: info().get('artifacts'), 'the Artifact', one.window)
        wait_for(lambda: info().get('agentStatus') == 'finished', 'finished', one.window)
        time.sleep(1.5)
        one.shot('p1-link')
        Page(click_link(one, opened, 'the link of the other computer')).ask('state')
        one.click(*ARTIFACTS)
        time.sleep(1)
        one.xd('key', 'Down', 'sleep', '.5')
        counts = [relay.count()]
        for _ in range(2):
            one.xd('key', 'Return')
            shown = Page(opened.next('the row of the panel'))
            assert page.read_text() in shown.content(), 'the page is not whole'
            counts.append(relay.count())
        first, again = counts[1] - counts[0], counts[2] - counts[1]
        assert max(first, again) < 10, f'an unchanged page came again: {first}, {again} messages'
        print('PASS: the page comes over the Ring, and only once')
        now = shown.send('take B, over the Ring')
        wait_for(lambda: any('take B, over the Ring' in prompt for prompt in Model.prompts), 'the answer', one.window)
        wait_for(lambda: now() == 'sent', 'the page knows', one.window)
        print('PASS: what the page sends reaches the agent on the other computer')

        # A slow line. The new page is the first row of the panel, which is still open.
        def another(count):
            relay.slow(0)
            page.write_text('<h1>Another</h1><!--' + base64.b64encode(os.urandom(500_000)).decode() + '-->')
            one.click(400, 700)
            one.submit('make a page')
            wait_for(lambda: len(info().get('artifacts', [])) == count, 'another Artifact', one.window)
            wait_for(lambda: info().get('agentStatus') == 'finished', 'finished', one.window)
            time.sleep(1.5)
            relay.slow(1_000_000)
        another(2)
        one.click(*ROW)
        time.sleep(1.5)
        one.shot('p2-on-its-way')
        one.click(*CANCEL)
        opened.nothing('a page that was cancelled')
        one.shot('p2-cancelled')
        for _ in range(3):
            one.click(*ROW)
            time.sleep(.2)
        wait_for(lambda: len(opened.read()) > opened.seen, 'one page for three clicks', one.window, seconds=45)
        opened.next('one page for three clicks')
        opened.nothing('a second page for three clicks')
        one.shot('p2-arrived')
        print('PASS: a slow page shows that it comes, can be cancelled, and comes once')
        another(3)
        one.click(*ROW)
        time.sleep(1.5)
        two.halt()
        wait_for(lambda: 'offline' in (shown.ask('state')['away'] or ''), 'the page says that its Host is offline', one.window, seconds=60)
        print('PASS: with its Host offline the page stays and says so')
        opened.nothing('a page that did not arrive')
        one.shot('p3-lost')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
        for machine in machines:
            machine.close()
        server.shutdown()
        relay.close()


def team(tmp, viewer, daemon, shots):
    """A Programmer (Claude Code) on one computer, Marketing (Codex) and a Reviewer (Pi) on the other, in one Project."""
    relay = Relay(tmp)
    machines = []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        projects = []
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machine = Machine(relay, tmp/name, viewer, daemon, shots and shots/name)
            machines.append(machine)
            projects += repositories(machine.tmp, 'riverbank', remote='https://example.com/riverbank.git')
            machine.env |= configure(machine.tmp/'home', projects[-1], server.server_port) | {'ENABLE_TOOL_SEARCH': 'false'}
            allow_tools(machine.tmp/'home')
            machine.command.insert(1, '--user-shell-env')
        one, two = machines
        form(one, two, relay)

        def info(machine, id):
            return next(it for it in reported(machine) if it['terminal'] == id)

        def begin(machine, project, agent, back):
            before = {it['terminal'] for it in reported(machine)}
            one.xd('key', 'ctrl+shift+t', 'sleep', '.5')
            if back:
                one.xd('key', *['shift+Tab'] * back, 'space', 'sleep', '.3')
            one.xd('key', 'ctrl+a')
            one.xd('type', '--delay', 8, '--', project)
            one.xd('sleep', 1, 'key', *['Tab'] * (agent + 2), 'space', 'Return')
            wait_for(lambda: len(reported(machine)) > len(before), 'the session starts', one.window)
            time.sleep(6)
            return next(it['terminal'] for it in reported(machine) if it['terminal'] not in before)

        builder = begin(one, projects[0], 0, 0)
        writer = begin(two, projects[1], 1, 1)
        reader = begin(two, projects[1], 2, 1)
        one.click(*BY_PROJECT)
        # The heading, then the session of this computer and those of the other one.
        rows = {builder: place('hr'), writer: place('hrr'), reader: place('hrrr')}

        def role(machine, id, down):
            menu(one, *rows[id], 5)
            one.xd('sleep', '.4', 'key', 'Home', *['Down'] * down, 'Return')
            wait_for(lambda: info(machine, id)['meta'].get('role'), 'the role', one.window)

        role(one, builder, 1)
        role(two, writer, 4)
        role(two, reader, 2)
        arrived = lambda text: any(text in prompt for prompt in Model.prompts)
        wait_for(lambda: arrived('Your role is Programmer now') and arrived('Your role is Marketing now') and arrived('Your role is Reviewer now'),
                 'all know their role', one.window, seconds=40)
        one.shot('t1-roles')
        print('PASS: agents on both computers get a role from one window')

        def say(word, tool, who=builder, **given):
            """Tell the Programmer, or Pi, to use this tool. Returns what it answered."""
            name, given = call(tool, **given)
            # Pi has the tools of Ottiri under that name alone.
            Model.commands, Model.results = {word: (name if who == builder else f'ottiri_{tool}', given)}, []
            one.click(*rows[who])
            one.xd('sleep', '.5')
            one.submit(f'{word} please')
            said = wait_for(lambda: Model.results and Model.results[-1], f'the answer to {word}', one.window, seconds=40)
            print('      ', word, said[:300])
            return said

        def find(word, role, who=builder):
            """The name of each teammate with this role, out of what the list of the agent says."""
            content = json.loads(say(word, 'terminals', who))
            text = content if isinstance(content, str) else content[0]['text']
            return [f"{it['host']}:{it['terminal']}" for it in json.loads(text)['terminals'] if it.get('role') == role and it.get('team')]

        def switch():
            menu(one, *place('h'), 3)
            time.sleep(2)

        assert find('nobodyyet', 'Marketing') == []
        switch()
        Model.answers = {'line about the ferry': 'The ferry runs from Monday.'}
        found, = find('whois', 'Marketing')
        assert found.endswith(f':{writer}')
        say('handover', 'send', target=found, text='Write a line about the ferry')
        wait_for(lambda: arrived('Write a line about the ferry'), 'the work on the other computer', one.window, seconds=40)
        wait_for(lambda: info(two, writer).get('agentStatus') == 'finished', 'its end', one.window)
        time.sleep(1)
        assert 'runs from Monday' in say('fetchit', 'read', target=found)
        one.shot('t2-handed-over')
        print('PASS: the Programmer finds Marketing on the other computer, hands over work and reads the result')

        Model.answers['review of the ferry'] = 'The ferry looks fine.'
        seen, = find('whoreads', 'Reviewer')
        assert seen.endswith(f':{reader}')
        say('pleasereview', 'send', target=seen, text='A review of the ferry')
        wait_for(lambda: arrived('A review of the ferry'), 'the work for Pi', one.window, seconds=40)
        wait_for(lambda: info(two, reader).get('agentStatus') == 'finished', 'its end', one.window)
        time.sleep(1)
        assert 'looks fine' in say('fetchreview', 'read', target=seen)
        back, = find('whobuilds', 'Programmer', reader)
        assert back.endswith(f':{builder}')
        say('askbuilder', 'send', reader, target=back, text='Which line is the newest?')
        wait_for(lambda: arrived('Which line is the newest?'), 'the question of Pi', one.window, seconds=40)
        assert sum('A review of the ferry' in it and 'From Ottiri Terminal' in it for it in Model.prompts) == 1
        one.shot('t2-pi')
        print('PASS: Pi on the other computer gets work, its answer is read, and it asks back')

        # While the other computer is off, a person turns the switch off.
        two.halt()
        time.sleep(2)
        switch()
        two.open()
        wait_for(lambda: len(reported(two)) == 2 and info(two, writer)['meta'].get('role') == 'marketing', 'the role after a restart', two.window)
        time.sleep(8)
        say('turnedoff', 'send', target=found, text='a word after the switch')
        say('piturnedoff', 'send', target=seen, text='a word after the switch')
        time.sleep(6)
        assert not arrived('a word after the switch')
        assert find('nobodynow', 'Marketing') == []
        switch()
        assert find('whoisback', 'Marketing') == [found]
        say('handmore', 'send', target=found, text='a word to the resumed agent')
        wait_for(lambda: arrived('a word to the resumed agent'), 'the work after the restart', one.window, seconds=40)
        say('pimore', 'send', target=seen, text='a word to the resumed Pi')
        wait_for(lambda: arrived('a word to the resumed Pi'), 'the work for Pi after the restart', one.window, seconds=40)
        one.shot('t3-back')
        print('PASS: a computer that was off learns the switch, and its resumed agent has its role and team')

        # Pi, then Codex, is the project manager and starts an agent on the other computer.
        home, = {it.split(':')[0] for it in find('whobuilds', 'Programmer', reader)}
        told = lambda text: sum(text in it for it in Model.prompts)

        def slowly(text):
            # Codex takes what comes at once as a paste, with the Return in it.
            one.xd('type', '--delay', 20, '--', text)
            one.xd('sleep', '.5', 'key', 'Return')

        for who, agent, below in ((reader, 'codex', 'hrrrr'), (writer, 'claude', 'hrrr')):
            harbour = f'the harbour for {agent}'
            named, ended = told('Your role is Project manager now'), told('which you started, finished its turn')
            menu(one, *rows[who], 5)
            one.xd('sleep', '.4', 'key', 'Home', *['Down'] * 6, 'Return')
            wait_for(lambda: told('Your role is Project manager now') > named, 'the role of the project manager', one.window, seconds=40)
            wait_for(lambda: info(two, who).get('agentStatus') == 'finished', 'it read that', one.window)
            time.sleep(2)
            before = {it['terminal'] for it in reported(one)}
            Model.answers[harbour] = 'The harbour opens in May.'
            Model.commands = {'hireone': ('ottiri_open', {'agent': agent, 'project': str(projects[0]), 'host': home,
                                                          'role': 'Researcher', 'firstMessage': f'Find out about {harbour}'})}
            one.click(*rows[who])
            one.xd('sleep', '.5')
            slowly('hireone please')
            wait_for(lambda: len(reported(one)) > len(before), 'the session it started', one.window, seconds=40)
            new, = {it['terminal'] for it in reported(one)} - before
            wait_for(lambda: told('which you started, finished its turn') > ended, 'the report to it', one.window, seconds=90)
            assert info(one, new).get('quiet') and info(one, new)['meta'].get('role') == 'researcher', info(one, new)
            wait_for(lambda: info(two, who).get('agentStatus') == 'finished', 'it read that too', one.window)
            time.sleep(2)
            one.shot(f't4-{agent}')
            Model.commands = {'dismissit': ('ottiri_close', {'terminal': f'{home}:{new}'})}
            one.click(*place(below))
            one.xd('sleep', '.5')
            slowly('dismissit please')
            if who == writer:
                # Codex asks the user before it ends anything. The first answer is to allow it.
                wait_for(lambda: info(two, who).get('agentStatus') == 'needs-you', 'the question of Codex', one.window, seconds=40)
                time.sleep(1)
                one.shot('t4-codex-asks')
                one.xd('key', 'Return')
            wait_for(lambda: {it['terminal'] for it in reported(one)} == before, 'the end of that session', one.window, seconds=40)
        print('PASS: Pi and Codex as project manager start an agent on the other computer, hear from it and close it')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
            machine.close()
        server.shutdown()
        relay.close()


def access(tmp, viewer, daemon, shots):
    """Links and Control between agents on the Ring's two computers, given in one window."""
    relay = Relay(tmp)
    machines = []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        projects = []
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machine = Machine(relay, tmp/name, viewer, daemon, shots and shots/name)
            machines.append(machine)
            projects += folders(machine.tmp, 'riverbank')
            machine.env |= configure(machine.tmp/'home', projects[-1], server.server_port) | {'ENABLE_TOOL_SEARCH': 'false'}
            allow_tools(machine.tmp/'home')
            machine.command.insert(1, '--user-shell-env')
        one, two = machines
        form(one, two, relay)

        def begin(machine, project, back, name):
            one.xd('key', 'ctrl+shift+t', 'sleep', '.5')
            if back:
                one.xd('key', *['shift+Tab'] * back, 'space', 'sleep', '.3')
            one.xd('key', 'ctrl+a')
            one.xd('type', '--delay', 8, '--', project)
            one.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
            wait_for(lambda: reported(machine), f'{name} starts', one.window)
            time.sleep(5)
            one.rename(name)
            wait_for(lambda: reported(machine)[0]['meta'].get('customTitle') == name, 'its name', one.window)
            return reported(machine)[0]['terminal']

        def rights(machine):
            return reported(machine)[0].get('rights') or {}

        def dialog(name):
            time.sleep(.5)
            one.click(150, 190)
            time.sleep(.4)
            one.click(*ACCESS)
            time.sleep(1.5)
            one.shot(name)

        # The panel starts with no button chosen: two more stops than from its last button.
        def press(back):
            one.xd('key', *['shift+Tab'] * back, 'space', 'sleep', '.5')

        def say(word, heard, wanted=True):
            one.xd('key', 'Escape', 'sleep', '.5')
            one.click(150, 190)
            one.xd('type', '--delay', 8, '--', f'{word} now')
            one.xd('sleep', '.4', 'key', 'Return')
            arrived = lambda: any(heard in prompt for prompt in Model.prompts)
            if wanted:
                wait_for(arrived, heard, one.window)
            else:
                time.sleep(8)
                assert not arrived(), heard

        # The Host chooser is before the folder. This computer first, then the other one.
        begin(one, projects[0], 0, 'Writer')
        helper = begin(two, projects[1], 1, 'Helper')

        def aim(target):
            Model.commands = {word: call('send', target=target, text=f'{word} hello')
                              for word in ('early', 'linked', 'unlinked', 'controlled', 'after')}
        aim('Helper')
        say('early', 'early hello', wanted=False)

        def result(word, tool, *wanted, **given):
            Model.commands, Model.results = {word: call(tool, **given)}, []
            say(word, word)
            found = lambda: next((it for it in Model.results if all(text in it for text in wanted)), None)
            print('      ', wait_for(found, f'the answer to {word}: {Model.results}', one.window)[:300])

        dialog('r1-before')
        press(3)
        one.shot('r2-choose')
        press(3)
        one.shot('r3-question')
        one.xd('key', 'Tab', 'Return')
        wait_for(lambda: rights(two).get('inbound') and rights(one).get('links'), 'the Link on both computers', one.window)
        time.sleep(1)
        one.shot('r4-linked')
        aim(f"{rights(one)['links'][0]['target']['host']}:{helper}")
        say('linked', 'linked hello')
        print('PASS: a Link to an agent on the other computer, given here, works')

        # Taken away while the other computer is off.
        two.halt()
        time.sleep(3)
        dialog('r5-away')
        press(4)
        time.sleep(4)
        one.shot('r6-owed')
        two.open()
        wait_for(lambda: reported(two) and not rights(two).get('inbound'), 'the removal, once the computer is back', one.window)
        time.sleep(2)
        one.shot('r7-removed')
        say('unlinked', 'unlinked hello', wanted=False)
        print('PASS: a Link removed while the other computer was off is gone when it returns')

        dialog('r8-control')
        press(4)
        one.xd('key', 'Tab', 'Return')
        wait_for(lambda: rights(one).get('control'), 'Control', one.window)
        time.sleep(3)
        one.shot('r9-controls')
        say('controlled', 'controlled hello')
        result('ringstate', 'ring_status', 'members')
        # Words that no device shows.
        result('ringwords', 'ring_approve', 'code_refused',
               code='abacus abdomen abide ability able abrasion abreast abroad')
        aim('Helper')
        print('PASS: with Control an agent sees the Ring, and this window looks up the words it gives')
        dialog('r10-control-on')
        press(4)
        wait_for(lambda: not rights(one).get('control'), 'Control taken away', one.window)
        time.sleep(3)
        one.shot('r11-control-off')
        say('after', 'after hello', wanted=False)
        print('PASS: Control reaches the other computer, and ends there too')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
        for machine in machines:
            machine.close()
        server.shutdown()
        relay.close()


def changes(tmp, viewer, daemon, shots):
    """The owner window dies during output, and the Host changes builds while in the Ring."""
    relay = Relay(tmp)
    machines = []
    second = None
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two = machines
        work, = folders(two.tmp, 'riverbank')

        def host(build, *args):
            return sp.run([build, '--profile', two.profile, *args], env=two.env, cwd=two.tmp, timeout=20,
                          capture_output=True, text=True)

        def changed(build, *args):
            result = host(build, *args)
            assert result.returncode == 0, result

        form(one, two, relay)
        pid = one.create_on(1, work)

        owner = one.window
        before = one.windows()
        second = sp.Popen(one.command, env=one.env, cwd=one.tmp, start_new_session=True)
        new = wait_for(lambda: [win for win in one.windows() if win not in before], 'second window', second)[0]
        one.xd('windowsize', '--sync', new, 1440, 900, 'windowraise', new, 'windowfocus', '--sync', new)
        time.sleep(4)
        one.click(150, 228)
        time.sleep(1)
        assert one.shell() == (work, pid)
        one.submit('clear; i=0; while [ $i -lt 400 ]; do i=$((i+1)); echo "line $i"; echo $i > at; sleep .03; done; echo > done')
        at = work/'at'
        wait_for(lambda: at.exists() and int(at.read_text() or 0) > 100, 'output', owner, second)
        os.kill(owner.pid, signal.SIGKILL)
        owner.wait()
        one.window = second
        assert int(at.read_text() or 0) < 300, 'the output ended before the window died'
        wait_for((work/'done').exists, 'end of the output', second, seconds=90)
        time.sleep(4)
        one.shot('c1-after-handover')
        one.xd('mousemove', 350, 127, 'mousedown', 1, 'mousemove', 700, 500, 'mousemove', 1370, 878, 'mouseup', 1)
        one.xd('key', 'ctrl+c')
        text = wait_for(lambda: one.copied().decode(), 'the copied screen', second)
        seen = [int(number) for number in re.findall(r'^line (\d+)\s*$', text, re.M)]
        assert len(seen) > 25 and seen == list(range(seen[0], 401)), text
        one.submit(f'echo x >> {work}/once')
        wait_for((work/'once').exists, 'input after the handover', second)
        time.sleep(1)
        assert (work/'once').read_text() == 'x\n'
        assert one.shell() == (work, pid)
        print('PASS: the owner window dies during output; the other one shows its end without a gap, same shell')

        def restart(build):
            """Stop window and Host of the other computer; continue with the pair at `build`."""
            two.command[0], two.daemon = str(build.parent/viewer.name), build
            two.open()
            wait_for(lambda: two.members() == 4, 'still in the Ring', two.window)

        def reached(name):
            """The kept session has a new process, reached from the first computer."""
            def fresh():
                (one.tmp/'back').unlink(missing_ok=True)
                one.ready()
                one.submit(f'echo {HERE} > {one.tmp}/back')
                time.sleep(.7)
                return (one.tmp/'back').exists() and (one.tmp/'back').read_text().split()
            where, now = wait_for(fresh, name, second)
            assert type(work)(where) == work and below(int(now), two.host_pid()), (where, now)
            return int(now)

        current = two.daemon
        other, = folders(two.tmp, 'next')
        shutil.copy2(viewer, other/viewer.name)
        shutil.copy2(daemon, other/daemon.name)
        with (other/daemon.name).open('ab') as image:
            image.write(b'X')  # Another build by digest, the same program.
        two.halt()
        changed(other/daemon.name, 'upgrade', '--from', current)
        restart(other/daemon.name)
        reached('the Host after the upgrade')
        one.shot('c2-upgraded')
        two.halt()
        changed(other/daemon.name, 'rollback', '--to', current)
        restart(current)
        reached('the Host after the rollback')
        assert one.members() == two.members() == 4
        print('PASS: upgrade and rollback between builds keep the membership')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
        stop(second)
        for machine in machines:
            machine.close()
        relay.close()


def code_on_screen(desk, name):
    """Read the code from a picture of the window, as a camera does."""
    desk.click(1016, 192)
    desk.click(1012, 377)
    time.sleep(1.5)
    desk.shot(name)
    read = [QR, '--quiet', '--raw']
    if WINDOWS:  # There is no zbarimg. A Python with these two packages reads it.
        read = [QR, '-c', 'import sys, PIL.Image, zxingcpp; print(zxingcpp.read_barcodes(PIL.Image.open(sys.argv[1]))[0].text)']
    found = sp.run([*read, str(desk.shots/f'{name}.png')], capture_output=True, text=True,
                   env=os.environ | {'LD_LIBRARY_PATH': str(QR.parents[1]/'lib/x86_64-linux-gnu')})
    assert found.stdout.startswith('osp1.'), (found.stdout[:20], found.stderr)
    return found.stdout.strip()


def phone_app(relay, code, folder):
    """The phone app's own code pairs, uses the first session it sees, and ends when it is removed."""
    (folder/'offer').write_text(code)
    return sp.Popen([PHONE, '--ignored', '--nocapture'], env=os.environ | {'OTTIRI_PHONE_DIR': str(folder), 'OTTIRI_LOCAL_RELAY': relay.trust},
                    stdout=(folder/'log').open('wb'), stderr=sp.STDOUT)


def phone(tmp, viewer, daemon, shots):
    """The phone app's own code pairs with the code on the screen."""
    relay = Relay(tmp)
    steps, other = folders(tmp, 'steps', 'other')
    processes = []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    (tmp/'one').mkdir(mode=0o700)
    one = Machine(relay, tmp/'one', viewer, daemon, (shots or tmp/'shots')/'one')
    try:
        project, = folders(one.tmp, 'riverbank')
        one.env |= configure(one.tmp/'home', project, server.server_port)
        one.command.insert(1, '--user-shell-env')
        one.open()
        one.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        one.xd('type', '--delay', 8, '--', project)
        one.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: reported(one), 'agent', one.window)
        one.ring()
        one.start(relay.url, join=False)
        wait_for(lambda: one.members() == 2, 'new Ring', one.window)
        time.sleep(3)  # The page allows the next step only when Create has ended.

        def shown(name):
            return code_on_screen(one, name)

        def scan(code, folder):
            processes.append(phone_app(relay, code, folder))
            return processes[-1]

        withdrawn = shown('p1-code')
        one.xd('key', 'Escape')
        time.sleep(1)
        late = scan(withdrawn, other)
        assert late.wait(timeout=40) != 0, 'a withdrawn code was accepted'
        assert one.members() == 2 and not (other/'paired').exists()
        print('PASS: closing the dialog withdraws the code')

        one.ring()
        code = shown('p2-code')
        assert code != withdrawn
        (steps/'stop').touch()
        device = scan(code, steps)
        wait_for((steps/'paired').exists, 'paired phone', device, one.window)
        wait_for(lambda: one.members() == 3, 'the phone in the Ring', one.window)
        time.sleep(1.5)
        one.shot('p3-paired')
        wait_for((steps/'typed').exists, 'the phone in the session', device, one.window)
        wait_for(lambda: any('asked from the phone' in text for text in Model.prompts), 'the question at the agent', device)
        print('PASS: a phone scans the code, sees the agent and asks it something')
        wait_for((steps/'stopped').exists, 'the Stop from the phone', device, one.window)
        print('PASS: a phone stops what the agent works on')

        device_menu(one, 1, 0, danger=True)
        one.shot('p4-remove')
        one.xd('key', 'Tab', 'Return')
        wait_for(lambda: one.members() == 2, 'the phone out of the Ring', one.window)
        assert device.wait(timeout=30) == 0, (steps/'log').read_text()[-2000:]
        time.sleep(1)
        one.shot('p5-removed')
        print('PASS: the removed phone knows and has no access')
    finally:
        for folder in (steps, other):
            if (folder/'log').exists():
                print((folder/'log').read_text()[-1500:])
        if one.showing():
            one.shot('last')
        one.close()
        for process in processes:
            stop(process)
        server.shutdown()
        relay.close()


class Gateway:
    """Signs subscriptions like the Push Gateway, with a key of its own."""
    def __init__(self, tmp):
        self.key = tmp/'gateway.key'
        sp.run(['openssl', 'genpkey', '-algorithm', 'ed25519', '-out', self.key], check=True, capture_output=True)
        public = sp.run(['openssl', 'pkey', '-in', self.key, '-pubout', '-outform', 'der'], check=True, capture_output=True)
        self.public = public.stdout[-32:]

    @staticmethod
    def text(data):
        return base64.urlsafe_b64encode(data).rstrip(b'=').decode()

    def subscription(self, ring, seconds):
        now = int(time.time())
        body = self.text(json.dumps({'v': 1, 'kid': self.text(hashlib.sha256(self.public).digest()[:8]), 'ringId': ring,
                                     'tier': 'hosted', 'purchaseRef': 'test', 'issuedAt': now,
                                     'expiresAt': now + seconds}, separators=(',', ':')).encode())
        message = self.key.with_name('message')
        message.write_bytes(b'ottiri-entitlement-v1\n' + body.encode())
        signed = sp.run(['openssl', 'pkeyutl', '-sign', '-rawin', '-inkey', self.key, '-in', message], check=True, capture_output=True)
        return f'oet1.{body}.{self.text(signed.stdout)}'


class AccessServer:
    """Ottiri's access server in local workerd, with an owner code of its own."""
    def __init__(self, tmp):
        folder = Path(os.environ['OTTIRI_RELAY_DIR']).parent/'push'
        with socket.create_server(('127.0.0.1', 0)) as free:
            port = free.getsockname()[1]
        self.process = sp.Popen(['node', '--experimental-strip-types', '--no-warnings=ExperimentalWarning', 'scripts/dev-access.ts',
                                 '--port', str(port)], cwd=folder, stdout=sp.PIPE, stderr=(tmp/'access.log').open('wb'), text=True)
        told = {}
        for line in self.process.stdout:
            if line.strip() == 'ready':
                break
            name, _, value = line.strip().partition('=')
            told[name] = value
        self.url, self.key, self.code = (told[name] for name in ('GATEWAY_URL', 'GATEWAY_PUBLIC_KEYS', 'OWNER_CODE'))

    def close(self):
        stop(self.process)


def grants(tmp, viewer, daemon, shots):
    """The owner makes a code, a friend's Ring uses it, and the owner takes it back."""
    server = AccessServer(tmp)
    relay = Relay(tmp, GATEWAY_PUBLIC_KEYS=server.key)
    machines = []
    try:
        for name in ('owner', 'friend'):
            (tmp/name).mkdir(mode=0o700)
            machine = Machine(relay, tmp/name, viewer, daemon, (shots or tmp/'shots')/name)
            machine.env['OTTIRI_LOCAL_ACCESS'] = server.url
            machines.append(machine)
        owner, friend = machines
        for machine in machines:
            machine.open()
            machine.ring()
            machine.start(relay.url, join=False)
            wait_for(lambda: machine.members() == 2, 'new Ring', machine.window)
            time.sleep(3)
        owner.shot('1-no-access')

        def enter(machine, code):
            machine.click(700, 268)
            machine.xd('key', 'ctrl+a')
            machine.xd('type', '--delay', 8, '--', code)
            machine.xd('key', 'Return', 'sleep', '3')
        # A button first; the field appears with the keyboard in it.
        for machine in machines:
            machine.click(1045, 700)
            time.sleep(1)
        owner.shot('1-enter')
        enter(friend, 'OTT-0123-4567-89AB-CDEF')
        friend.says('This code does not exist')
        friend.shot('1-wrong-code')
        print('PASS: a Ring without access says what it needs, and a wrong code gives nothing')
        enter(owner, server.code.lower())
        owner.says('Access for life')
        owner.shot('2-owner')
        owner.click(1029, 700)
        time.sleep(2)
        owner.shot('3-nobody')

        def clip(machine):
            return machine.copied().decode()
        owner.own_clipboard()
        owner.click(754, 700)
        owner.xd('type', '--delay', 8, '--', 'Jonas')
        owner.xd('key', 'Return', 'sleep', '3')
        owner.shot('4-code')
        owner.click(954, 288)
        code = wait_for(lambda: re.fullmatch(r'OTT(-[0-9A-Z]{4}){4}', clip(owner)), 'the code in the clipboard', owner.window).group()
        print('PASS: the owner makes a code and copies it')
        enter(friend, code)
        month = time.strftime('%Y-%m-%d', time.gmtime(time.time() + 30 * 24 * 3600))
        friend.says(f'Access until {month}')
        friend.shot('2-access')
        print('PASS: the code gives the other Ring access for its time')

        owner.click(544, 192)
        owner.click(1029, 700)
        owner.says(f'Until {month}')
        owner.shot('5-used')
        owner.click(1046, 288)
        time.sleep(1)
        owner.shot('6-change')
        owner.click(807, 295)
        owner.says('Changed.')
        time.sleep(1)
        owner.shot('7-for-life')
        # The other Ring learns it from the server, after a restart at the latest.
        stop(friend.window)
        friend.open()
        friend.says('Access for life')
        friend.ring()
        friend.shot('3-for-life')
        print('PASS: the owner changes how long it lasts; a restarted window knows it')

        owner.click(1046, 288)
        time.sleep(1)
        owner.shot('8-line')
        owner.click(1029, 361)
        time.sleep(1)
        owner.shot('9-sure')
        # From the question to the person, the list of people and the computers.
        owner.xd('key', 'Escape', 'Escape', 'Escape')
        time.sleep(1)
        owner.shot('10-kept')
        owner.click(1029, 700)
        time.sleep(3)
        owner.click(1046, 288)
        time.sleep(1)
        owner.click(1029, 361)
        time.sleep(1)
        owner.xd('key', 'Tab', 'Return')
        time.sleep(3)
        owner.shot('11-taken-back')
        stop(friend.window)
        friend.open()
        friend.ring()
        friend.says('Access ended, works until')
        friend.shot('4-taken-back')
        print('PASS: taken back, the other window says until when it still works')
        owner.click(1046, 288)
        time.sleep(3)
        owner.shot('12-removed')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
            machine.close()
        relay.close()
        server.close()


def hosted(tmp, viewer, daemon, shots):
    """A Relay run like the hosted one: sessions need a subscription, and messages are counted."""
    gateway = Gateway(tmp)
    relay = Relay(tmp, GATEWAY_PUBLIC_KEYS=gateway.text(gateway.public))
    steps, = folders(tmp, 'steps')
    machines, processes = [], []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, (shots or tmp/'shots')/name))
        one, two = machines
        project, work = folders(two.tmp, 'riverbank', 'work')
        two.env |= configure(two.tmp/'home', project, server.server_port)
        two.command.insert(1, '--user-shell-env')
        form(one, two, relay)
        two.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        two.xd('type', '--delay', 8, '--', project)
        two.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: reported(two), 'agent', two.window)
        time.sleep(3)
        one.shot('h1-tree')
        two.ring()
        two.shot('h2-limited')
        print('PASS: a Ring without a subscription forms')

        token = json.loads((state_of(two.profile/'home')/'daemon/ring/roster.json').read_text())['rosters'][-1].split('.')[1]
        ring = json.loads(base64.urlsafe_b64decode(token + '=' * (-len(token) % 4)))['ringId']
        (steps/'subscription').write_text(gateway.subscription(ring, 3600))
        device = phone_app(relay, code_on_screen(two, 'h3-code'), steps)
        processes.append(device)
        wait_for((steps/'typed').exists, 'the phone in the session', device, two.window)
        time.sleep(3)
        two.shot('h4-subscribed')
        two.xd('key', 'Escape')
        pid = one.create_on(1, work)
        print('PASS: the subscription from the phone opens the sessions to every device, without a restart')

        def cost(name, seconds, act=lambda: None):
            before = relay.count()
            act()
            time.sleep(seconds)
            used = relay.count() - before
            print(f'COUNT {name}: {used} messages')
            return used
        time.sleep(5)
        idle = cost('60 s, one open session, nothing happens', 60)
        cost('100 typed letters', 3, lambda: one.xd('type', '--delay', 60, '--', 'x' * 100))
        one.xd('key', 'control+u')
        cost('20 s of steady output', 22, lambda: one.submit('i=0; while [ $i -lt 400 ]; do i=$((i+1)); echo "line $i"; sleep .05; done'))
        cost('10 s flood', 14, lambda: one.submit('timeout 10 yes 1234567890'))

        # More than the connection carries. What was left out is in the state that follows.
        # In Git Bash seq writes each line alone, 7,000 in a second.
        one.submit('seq 1 1500000 > numbers; cat numbers' if WINDOWS else 'seq 1 1500000')
        time.sleep(12)

        def screen():
            one.xd('mousemove', 350, 127, 'mousedown', 1, 'mousemove', 700, 500, 'mousemove', 1370, 878, 'mouseup', 1)
            one.xd('key', 'ctrl+c', 'sleep', '.3')
            text = one.copied().decode()
            return [int(number) for number in re.findall(r'^(\d+)\s*$', text, re.M)]
        seen = screen()
        assert len(seen) > 25 and seen == list(range(seen[0], 1500001)), seen
        one.xd('key', *['shift+Prior'] * 10)
        time.sleep(1)
        above = screen()
        assert len(above) > 25 and above == list(range(above[0], above[-1] + 1)) and above[-1] < seen[0], above
        one.xd('key', 'shift+End')
        print('PASS: the end of a long output is complete, also above the screen')

        def stopped(flood):
            """How long Ctrl+C takes to reach a program that prints without end."""
            mark = work/'stopped'
            one.submit(f'sh -c "trap : INT; {flood}; date +%s%N > {mark}"')
            time.sleep(4)
            pressed = time.time()
            one.xd('key', 'control+c')
            wait_for(mark.exists, 'the end of the flood', one.window)
            time.sleep(.3)
            late = int(mark.read_text()) / 1e9 - pressed
            mark.unlink()
            print(f'COUNT Ctrl+C in {flood}: {late:.2f} s')
            return late
        late = [stopped(flood) for flood in ("yes 'flood flood flood flood flood flood'", 'base64 -w 100 /dev/urandom') for _ in range(2)]
        assert max(late) < 1.5, late
        assert one.shell() == (work, pid)
        # A whole idle day may take at most a tenth of the limit.
        assert idle * 60 * 24 < 200_000, idle
        print('PASS: an open window at rest leaves the daily limit alone')
    finally:
        if (steps/'log').exists():
            print((steps/'log').read_text()[-1500:])
        for machine in machines:
            if machine.showing():
                machine.shot('last')
            machine.close()
        for process in processes:
            stop(process)
        server.shutdown()
        relay.close()


def day(tmp, viewer, daemon, shots):
    """One working day: three agents and shells on this computer, an SSH Host and a Ring Host, a
    phone, a lost network, a suspended computer, an upgrade, the way back and the next morning."""
    relay = Relay(tmp)
    machines, processes = [], []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, (shots or tmp/'shots')/name))
        one, two = machines
        tower, tools, steps = folders(one.tmp, 'tower', 'tools', 'steps')
        meadow, harbor = folders(one.tmp, 'meadow', 'harbor')
        river, = folders(two.tmp, 'riverbank')
        orchard, attic = folders(tower, 'orchard', 'attic')
        for desk, project in ((one, meadow), (two, river)):
            desk.env |= configure(desk.tmp/'home', project, server.server_port)
            desk.command.insert(1, '--user-shell-env')
        there = configure(tower, orchard, server.server_port) | {'PATH': os.environ['PATH']}
        processes.append(second_host(one, tower, tools, '--user-shell-env', env=there))
        far = SimpleNamespace(profile=tower/'.ottiri-local')

        def go(words):
            """Show a session the way a person finds it."""
            one.xd('key', 'ctrl+shift+k', 'sleep', '.6')
            one.xd('type', '--delay', 12, '--', words)
            one.xd('sleep', 1, 'key', 'Return', 'sleep', '1.2')

        def agent(host, back, steps, project):
            one.xd('key', 'ctrl+shift+t', 'sleep', '.6')
            if back:
                one.xd('key', *['shift+Tab'] * back, 'space', 'sleep', '.3')
            one.xd('key', 'ctrl+a')
            one.xd('type', '--delay', 8, '--', project)
            one.xd('sleep', 1, 'key', *['Tab'] * (steps + 1), 'space', 'sleep', '.5')
            one.shot(f'd-new-{project.name}')
            one.xd('key', 'Return')
            wait_for(lambda: info(host, project), f'agent in {project}', one.window)
            time.sleep(5)

        def info(host, project):
            return next((it for it in reported(host) if Path(it['spec']['cwd']) == Path(str(project))), None)

        def ask(host, project, words, wanted):
            one.submit(words)
            time.sleep(.4)
            # Again, for an agent that took the first one as part of a paste. Else it would answer its question.
            if not any(words in text for text in Model.prompts):
                one.xd('key', 'Return')
            wait_for(lambda: info(host, project).get('agentStatus') == wanted, f'{project.name} {wanted}', one.window)

        # Morning: two computers, a phone and an SSH Host.
        form(one, two, relay)
        agent(one, 0, 1, meadow)
        one.ring()
        phone = phone_app(relay, code_on_screen(one, 'd1-phone'), steps)
        processes.append(phone)
        wait_for((steps/'typed').exists, 'the phone in the session', phone, one.window)
        wait_for(lambda: any('asked from the phone' in text for text in Model.prompts), 'the question', phone)
        time.sleep(1)
        one.shot('d2-phone')
        one.xd('key', 'Escape')
        add_ssh(one, 'tower')
        wait_for((one.tmp/'links-tower').exists, 'the SSH Host', one.window)
        time.sleep(2)
        one.shot('d3-hosts')
        one.xd('key', 'Escape')
        agent(two, 1, 2, river)
        agent(far, 2, 3, orchard)
        shell = (harbor, one.create_on(3, harbor))
        one.xd('key', 'ctrl+1', 'sleep', 1)
        one.shot('d4-board')
        print('PASS: three agents on three Hosts, a shell and a phone')

        # Two agents ask at the same time. Both are answered from the Inbox.
        Model.commands = {'jetty': 'touch jetty', 'ferry': 'touch ferry'}
        one.xd('key', 'ctrl+3')
        go('meadow')
        ask(one, meadow, 'build the jetty', 'needs-you')
        go('riverbank')
        ask(two, river, 'build the ferry', 'needs-you')
        go('orchard')
        ask(far, orchard, 'slow question', 'working')
        one.xd('key', 'ctrl+2', 'sleep', 1.5)
        one.shot('d5-inbox')
        done = lambda: (meadow/'jetty').exists() + (river/'ferry').exists()
        for count in (1, 2):
            # The answered session stays on the screen. The next one is the first in the list.
            one.click(200, 196)
            time.sleep(1)
            one.click(*YES)
            wait_for(lambda: done() == count, f'answer {count}', one.window)
            time.sleep(1.5)
            one.shot(f'd6-answer-{count}')
        for host, project in ((one, meadow), (two, river), (far, orchard)):
            wait_for(lambda: info(host, project).get('agentStatus') == 'finished', f'{project} done', one.window)
        print('PASS: two questions at once from two Hosts, both answered in the Inbox')

        # The network is gone. Work here goes on, and nothing typed for elsewhere arrives later.
        relay.stop()
        (one.tmp/'cut-tower').touch()
        for link in (one.tmp/'links-tower').read_text().split():
            with contextlib.suppress(ProcessLookupError):
                os.kill(int(link), signal.SIGKILL)
        one.xd('key', 'ctrl+3')
        go('harbor')
        assert one.shell() == shell
        go('riverbank')
        one.submit('typed without a network')
        time.sleep(6)
        one.shot('d7-no-network')
        relay.start()
        (one.tmp/'cut-tower').unlink()
        time.sleep(12)
        for host, project, words in ((two, river, 'after the network ferried'), (far, orchard, 'after the network picked')):
            go(project.name)
            ask(host, project, words, 'finished')
            wait_for(lambda: any(words in text for text in Model.prompts), words, one.window)
        assert not any('typed without a network' in text for text in Model.prompts), 'typed text arrived later'
        print('PASS: the network goes and returns; local work continues, the agents elsewhere are back')

        # The computer sleeps: its window, Host, links and shells all stop.
        if WINDOWS:
            import win
        def family():
            ours = {one.window.pid, one.host_pid()}
            if WINDOWS:
                return ours.union(*map(win.below, ours))
            listed = sp.check_output(['ps', '-A', '-o', 'pid=,ppid='], text=True)
            pairs = [tuple(map(int, line.split())) for line in listed.splitlines()]
            for _ in range(6):
                ours |= {pid for pid, parent in pairs if parent in ours}
            return ours
        asleep = family()
        for pid in asleep:
            with contextlib.suppress(ProcessLookupError): # ended since it was listed
                win.Handle(pid).pause(True) if WINDOWS else os.kill(pid, signal.SIGSTOP)
        time.sleep(75)
        for pid in asleep:
            with contextlib.suppress(OSError):
                win.Handle(pid).pause(False) if WINDOWS else os.kill(pid, signal.SIGCONT)
        time.sleep(10)
        one.shot('d8-awake')
        go('harbor')
        assert one.shell() == shell
        for host, project, words in ((one, meadow, 'awake in the meadow'), (two, river, 'awake at the river'),
                                     (far, orchard, 'awake in the orchard')):
            go(project.name)
            ask(host, project, words, 'finished')
            wait_for(lambda: any(words in text for text in Model.prompts), words, one.window)
        print('PASS: after 75 seconds asleep every session on every Host answers')

        # Upgrade from the window, and back with the command. Only the sessions of this computer start again.
        pair = one.daemon.parent
        newer = build(pair, one.tmp/'newer', b'0123456789ab', 5000)
        others = [info(two, river)['pid'], info(far, orchard)['pid']]
        conversation = info(one, meadow)['spec']['sessionId']
        for folder in (newer, pair):
            if folder == newer:
                offer(one, f'd9-{folder.name}')
                update(one)
                runs(one, folder, folder.name)
            else:
                go_back(one, newer, pair)
            time.sleep(8)
            one.shot(f'd9-{folder.name}-runs')
            assert [info(two, river)['pid'], info(far, orchard)['pid']] == others
            assert info(one, meadow)['spec']['sessionId'] == conversation
            assert one.members() == two.members() == 5
            for host, project in ((one, meadow), (two, river), (far, orchard)):
                words = f'{folder.name} asks {project.name}'
                go(project.name)
                ask(host, project, words, 'finished')
                wait_for(lambda: any(words in text for text in Model.prompts), words, one.window)
        print('PASS: upgrade and way back in the Ring; every conversation goes on, other Hosts untouched')

        # Evening: the window closes. Next morning everything is still there.
        go('harbor')
        shell = one.shell()
        stop(one.window)
        time.sleep(2)
        one.open()
        time.sleep(4)
        one.shot('d10-morning')
        go('harbor')
        assert one.shell() == shell
        go('orchard')
        ask(far, orchard, 'good morning', 'finished')
        print('PASS: the window closes and opens; the work is still there')
    finally:
        for machine in machines:
            if machine.showing():
                machine.shot('last')
            machine.close()
        for process in processes:
            stop(process)
        server.shutdown()
        relay.close()


def try_on(desk, back, folder, host):
    """Create a session on the Host `back` stops before the folder. None: not on `host`."""
    pid = desk.create_on(back, folder)
    return pid if below(pid, host) else None


def below(pid, ancestor):
    """Whether `ancestor` started this process, directly or not."""
    if WINDOWS:
        import win
        return pid in win.below(ancestor)
    while pid > 1 and pid != ancestor:
        pid = int(sp.check_output(['ps', '-o', 'ppid=', '-p', str(pid)]))
    return pid == ancestor


def back(desk, folder, pid):
    """Whether typed text reaches that shell again."""
    receipt = desk.tmp/'back'
    desk.ready()
    desk.submit(f'echo {HERE} > {receipt}')
    time.sleep(.5)
    if not receipt.exists() or len(found := receipt.read_text().split()) != 2:
        return False
    return (type(folder)(found[0]), int(found[1])) == (folder, pid)


def membership(tmp, viewer, daemon, shots):
    relay = Relay(tmp)
    machines = []
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            machines.append(Machine(relay, tmp/name, viewer, daemon, shots and shots/name))
        one, two = machines
        with watched(machines) as contacts:
            one.open()
            assert not (one.profile/'xdg/data/ring').exists(), 'Ring state before anyone asked for it'
            one.ring()
            one.start('wss://192.0.2.1:9', join=False)
            time.sleep(1)
            one.shot('1-foreign-relay')
            assert not (one.profile/'xdg/data/ring').exists(), 'Ring state after a refused Relay'
            one.start(relay.url, join=False)
            wait_for(lambda: one.members() == 2, 'new Ring', one.window)
            time.sleep(1)
            one.shot('2-created')
            print('PASS: a refused address leaves nothing behind; the window creates a Ring')

            # Without the test mode the window offers the hosted Relay. Only looked at: no test may use it.
            (tmp/'three').mkdir(mode=0o700)
            three = Machine(relay, tmp/'three', viewer, daemon, shots and shots/'three')
            machines.append(three)
            del three.env['OTTIRI_LOCAL_RELAY']
            three.env['OTTIRI_LOCAL_UPDATES'] = ''  # A build with the update key would ask the real server.
            three.open()
            three.ring()
            three.shot('1-offer')
            three.halt()
            # A certificate that nobody vouches for.
            three.env['OTTIRI_LOCAL_RELAY'] = '1'
            del three.env['OTTIRI_LOCAL_UPDATES']
            three.open()
            three.ring()
            three.start(relay.url, join=False)
            time.sleep(8)
            three.shot('2-untrusted')
            assert three.members() == 0, 'a Ring over an untrusted connection'
            machines.pop().close()
            print('PASS: the Relay needs a valid certificate')

            two.open()
            two.ring()
            two.start(relay.url, join=True)
            old = two.words()
            two.shot('1-words')
            # Escape withdraws them. Settings stays.
            two.xd('key', 'Escape')
            time.sleep(1)
            two.shot('2-withdrawn')
            one.approve(old)
            time.sleep(2)
            one.shot('3-withdrawn-words')
            assert one.members() == 2, 'withdrawn words were accepted'
            # The refused words stay in the field, selected: typing replaces them.
            two.start(relay.url, join=True)
            one.approve(two.words())
            wait_for(lambda: one.members() == two.members() == 4, 'both computers in the Ring', one.window, two.window)
            time.sleep(1)
            one.shot('4-added')
            two.shot('3-joined')
            print('PASS: withdrawn words are refused, new ones add the computer')

            # Everything again: windows, Hosts and the Relay.
            relay.stop()
            time.sleep(1)
            two.shot('4-relay-gone')
            for machine in machines:
                machine.halt()
            relay.start()
            for machine in machines:
                machine.open()
                machine.ring()
            time.sleep(4)
            one.shot('5-restarted')
            two.shot('5-restarted')
            assert one.members() == two.members() == 4
            print('PASS: membership survives a restart of windows, Hosts and Relay')

            device_menu(two, 0, 2, danger=True)
            two.shot('6-leave')
            two.xd('key', 'Tab', 'Return')
            wait_for(lambda: two.members() == 0, 'the Host has left', two.window)
            wait_for(lambda: one.members() == 2, 'the other computer knows', one.window)
            time.sleep(1)
            one.shot('6-alone')
            two.shot('7-left')
            two.start(relay.url, join=True)
            one.approve(two.words())
            wait_for(lambda: one.members() == two.members() == 4, 'joined again', one.window, two.window)
            # A menu closes when its row changes, as when that computer comes online.
            time.sleep(4 if WINDOWS else 1)
            # The other computer is the second row.
            device_menu(one, 1, 2, danger=True)
            one.shot('7-remove')
            one.xd('key', 'Tab', 'Return')
            wait_for(lambda: one.members() == 2 and two.members() == 0, 'removed', one.window, two.window)
            time.sleep(1)
            two.shot('8-removed')
            print('PASS: leave, join again, and removal by the other computer')
            for machine in machines:
                outside = {path.name for path in (machine.tmp/'home').rglob('*')}
                assert not [name for name in outside if 'ottiri' in name or 'ring' in name], outside
            print('PASS: no Ring state outside the profiles')
        assert LOOPBACK in contacts, 'the check sees no connection at all'
        assert contacts <= {LOOPBACK}, contacts
        print('PASS: no connection outside loopback seen at any time')
    finally:
        for machine in machines:
            if sys.exc_info()[0]:
                for log in machine.tmp.rglob('*.log'):
                    print('LOG', machine.name if hasattr(machine, 'name') else machine.tmp.name, log.name, log.read_text(errors='replace')[-6000:])
            if machine.showing():
                machine.shot('last')
            machine.close()
        relay.close()


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('part', choices=['membership', 'hosts', 'projects', 'aliases', 'agents', 'artifacts', 'access', 'team', 'changes', 'phone', 'hosted', 'grants', 'day'])
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    parser.add_argument('--delay', type=int, default=DELAY, help='of the Relay in ms, each way')
    parser.add_argument('--phone', type=Path, help='the test program native_window of apps/mobile/crates/ffi, for `phone`, `hosted` and `day`')
    parser.add_argument('--qr', type=Path, help='zbarimg, for `phone`, `hosted` and `day`; on Windows a Python with zxing-cpp and pillow')
    args = parser.parse_args()
    DELAY, PHONE, QR = args.delay, args.phone, args.qr
    for tool in () if MAC or WINDOWS else ('Xvfb', 'xdotool'):
        if not shutil.which(tool):
            raise SystemExit(f'Missing {tool}')
    if args.shots:
        args.shots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='or-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=WINDOWS) as folder:
        globals()[args.part](Path(folder), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
