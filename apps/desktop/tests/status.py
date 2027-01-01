"""What a Host says about the real Claude Code and Codex CLIs where no hook reports it: a refused
permission question, a turn that is stopped, Enter with nothing to send, the question whether to trust a folder, replies
that wait until Codex can take them, and replies that open a completion menu.

Drives a private Host over its own socket, without a window. A model server on this machine
answers. No account, credential or remote service is used."""
import argparse
import base64
import json
from pathlib import Path
import re
import shutil
import socket
import struct
import subprocess as sp
import sys
import tempfile
import threading
import time
import uuid
from http.server import ThreadingHTTPServer

from agents import KIND_JSON, Model, configure
from endpoint import WINDOWS, installed, own_environment, reachable
from pair import stop, wait_for

PNG = base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==')
DOWN, ESC, ENTER, UP = '\x1b[B', '\x1b', '\r', '\x1b[A'


class Host:
    """One Host in user environment mode with its own home, and one connection to it."""

    def __init__(self, tmp, daemon):
        self.tmp, self.said, self.printed, self.answers, self.count = tmp, {}, {}, {}, 0
        self.sessions, self.since, self.background, self.info, self.links = {}, {}, {}, {}, []
        for name in ('home', 'runtime'):
            (tmp/name).mkdir(mode=0o700)
        self.trusted, self.unknown = tmp/'riverbank', tmp/'unknown'
        for folder in (self.trusted, self.unknown):
            folder.mkdir()
        sp.run(['git', 'init', '-q', str(self.unknown)], check=True)
        self.model = ThreadingHTTPServer(('127.0.0.1', 0), Model)
        threading.Thread(target=self.model.serve_forever, daemon=True).start()
        self.env = env = own_environment(tmp/'home') | {'XDG_RUNTIME_DIR': str(tmp/'runtime'), 'OTTIRI_LOCAL_RELAY': '1'}
        env |= configure(tmp/'home', self.trusted, self.model.server_port, sandbox='')
        # Claude would look for a tool first; the model here cannot.
        env['ENABLE_TOOL_SEARCH'] = 'false'
        settings = tmp/'home/.claude/settings.json'
        kept = json.loads(settings.read_text())
        kept['permissions']['allow'] = ['mcp__ottiri']
        settings.write_text(json.dumps(kept))
        # A name as Codex's own models have: the Host reads its composer only then.
        config = tmp/'home/.codex/config.toml'
        config.write_text(config.read_text().replace('model = "mock"', 'model = "mock-1"'))
        self.log = (tmp/'host.log').open('wb')
        self.program = installed(daemon, tmp)
        self.serve(self.program)

    def serve(self, daemon):
        self.process = sp.Popen([str(daemon), '--user-shell-env', '--profile', str(self.tmp/'profile'), 'serve'],
                                env=self.env, cwd=self.tmp, stdout=self.log, stderr=self.log)
        path = self.tmp/'profile/xdg/runtime/ottirid.sock'
        self.link = wait_for(lambda: reachable(path), 'the Host', self.process)
        self.send({'t': 'hello', 'protocol': {'min': 1, 'max': 1}, 'version': 'test', 'capabilities': ['term.open-url']})
        threading.Thread(target=self.read, daemon=True).start()

    def send(self, message):
        body = json.dumps(message).encode()
        self.link.sendall(struct.pack('>IB', len(body) + 1, KIND_JSON) + body)

    def read(self):
        stream = self.link.makefile('rb')
        while len(head := stream.read(5)) == 5:
            size, kind = struct.unpack('>IB', head)
            body = stream.read(size - 1)
            if kind != KIND_JSON:
                self.printed.setdefault(str(uuid.UUID(bytes=body[:16])), bytearray()).extend(body[16:])
                continue
            message = json.loads(body)
            if message['t'] == 'terminals':
                self.listed = {info['terminal'] for info in message['list']}
                for info in message['list']:
                    self.since[info['terminal']] = info.get('statusAtMs')
                    self.sessions[info['terminal']] = info['spec'].get('sessionId')
                    self.background[info['terminal']] = info.get('background')
                    self.info[info['terminal']] = info
                    said = self.said.setdefault(info['terminal'], [])
                    now = info.get('agentStatus'), info.get('permissionPrompt')
                    if not said or said[-1] != now:
                        said.append(now)
            elif message['t'] == 'term.open-url':
                self.links.append(message['url'])
            elif message['t'] == 'res':
                self.answers[message.get('id')] = message

    def ask(self, message):
        self.count += 1
        number = self.count
        self.send(message | {'id': number})
        answer = wait_for(lambda: self.answers.get(number), message['t'], self.process)
        assert 'ok' in answer, answer

    def start(self, agent, folder, size=(100, 30), **spec):
        id = str(uuid.uuid4())
        self.ask({'t': 'term.open', 'spec': {
            'terminal': id, 'cwd': str(folder), 'agent': agent, 'shellMode': 'claude',
            'cols': size[0], 'rows': size[1], 'meta': {}} | spec})
        self.ask({'t': 'term.attach', 'terminal': id})
        time.sleep(6)
        return id

    def keys(self, id, *keys, pause=.2):
        for key in keys:
            self.send({'t': 'term.input', 'terminal': id, 'data': key})
            time.sleep(pause)

    def type(self, id, text):
        self.keys(id, *text, pause=.008)
        # Codex takes an Enter right after fast typing for a line of pasted text.
        time.sleep(.4)

    def status(self, id):
        return self.said[id][-1][0]

    def seen(self, id):
        return [status for status, _ in self.said[id]]

    def until(self, id, wanted, what, seconds=15):
        try:
            return wait_for(lambda: self.status(id) == wanted, what, self.process, seconds=seconds)
        except TimeoutError:
            raise TimeoutError(f'{what}: {self.seen(id)}') from None

    def submit(self, id, text):
        reply = str(uuid.uuid4())
        self.ask({'t': 'term.submit', 'terminal': id, 'reply': reply, 'text': text})
        return reply

    def reply(self, id, reply):
        self.ask({'t': 'term.submit-status', 'terminal': id, 'replies': [reply]})
        return self.answers[self.count]['ok'][0]['state']

    def sent(self, id, text, what=None, seconds=10):
        """Submits `text`; it is sent soon, with one Enter."""
        reply = self.submit(id, text)
        try:
            wait_for(lambda: self.reply(id, reply) == 'sent', what or text, self.process, seconds=seconds)
        except TimeoutError:
            raise TimeoutError(f'{what or text}: {self.reply(id, reply)}') from None
        if self.info[id]['spec']['agent'] == 'pi':
            return
        log = (self.tmp/'host.log').read_text(errors='replace').splitlines()
        assert sum(reply in line and 'Enter written' in line for line in log) == 1, (text, 'one Enter')

    def stop(self, id, since=None):
        """Asks for a Stop as the button does. Returns why it was refused."""
        self.count += 1
        number = self.count
        self.send({'t': 'term.stop', 'terminal': id, 'statusAtMs': since or self.since[id], 'id': number})
        return wait_for(lambda: self.answers.get(number), 'the Stop', self.process).get('err')

    def tool(self, name, error=False, **given):
        """Calls one of Ottiri's tools as the user."""
        call = {'jsonrpc': '2.0', 'id': 1, 'method': 'tools/call', 'params': {'name': name, 'arguments': given}}
        said = sp.run([str(self.program), 'mcp', '--socket', str(self.tmp/'profile/xdg/runtime/ottirid.sock')], env=self.env,
                      input=json.dumps(call) + '\n', capture_output=True, text=True, timeout=60).stdout
        result = next(one for one in map(json.loads, said.splitlines()) if one.get('id') == 1)['result']
        assert bool(result.get('isError')) == error, (name, given, result)
        if error:
            return json.loads(result['content'][0]['text'])
        return result['structuredContent']

    def conversation(self, id):
        """What the agent keeps of the conversation, one line per entry."""
        files = [*self.tmp.glob('home/.claude/projects/*/*.jsonl'), *self.tmp.glob('home/.codex/sessions/**/*.jsonl'),
                 *self.tmp.glob('home/.pi/agent/sessions/*/*.jsonl')]
        return [line for file in files if (self.sessions[id] or '?') in file.name for line in file.read_text().splitlines()]

    def close(self, raw=None):
        for id, printed in list(self.printed.items()) if raw else ():
            (raw/f'{id}.raw').write_bytes(bytes(printed))
        for id in self.said:
            self.send({'t': 'term.close', 'terminal': id})
        time.sleep(1)
        stop(self.process)
        self.model.shutdown()
        self.log.close()


def refused(host, size):
    id = host.start('claude', host.trusted, size)
    asked = lambda: host.said[id][-1][0] == 'needs-you' and (host.said[id][-1][1] or {}).get('options')

    def turn(word='touch never-made'):
        if host.seen(id)[-1]:
            # The model gets the refusal together with the next prompt, and only answers that.
            host.type(id, 'go on, slow')
            host.keys(id, ENTER)
            host.until(id, 'working', 'the turn between')
            host.until(id, 'finished', 'the turn between')
        host.type(id, f'please {word}')
        host.keys(id, ENTER)
        host.until(id, 'working', 'the turn')

    def question(*word):
        turn(*word)
        wait_for(asked, 'the question', host.process)
        return host.said[id][-1][1]

    def over(what):
        host.until(id, 'finished', what)
        # Nothing late may bring the question back.
        time.sleep(7)
        assert host.status(id) == 'finished', (what, host.seen(id))

    prompt = question()
    assert prompt['options'][-1]['label'].startswith('No'), prompt
    host.keys(id, str(len(prompt['options'])))
    over('"No" by its number')
    question()
    host.keys(id, *[DOWN] * (len(prompt['options']) - 1), ENTER)
    over('"No" with the arrows')
    prompt = question()
    host.ask({'t': 'term.answer', 'terminal': id, 'prompt': prompt['id'], 'option': len(prompt['options']) - 1})
    over('"No" from another window')
    for word in 'new-file', 'web-page':
        prompt = question(word)
        host.keys(id, str(len(prompt['options'])))
        over(f'"No" to {word}')
    # Answered before Claude Code reports that it asks.
    turn()
    time.sleep(2)
    host.keys(id, str(3))
    over('a quick "No"')
    # A new prompt at once after "No" is a new turn, whatever is still on the screen.
    host.type(id, 'slow question')
    host.keys(id, ENTER)
    host.until(id, 'working', 'the next turn')
    time.sleep(3)
    assert host.status(id) == 'working', host.seen(id)
    host.until(id, 'finished', 'its end')
    # "Yes" still runs the command, and the turn goes on until Claude Code says it ended.
    before = len(host.said[id])
    question('touch made')
    host.keys(id, '1')
    host.until(id, 'finished', 'the approved command')
    assert (host.trusted/'made').exists() and not (host.trusted/'never-made').exists()
    assert 'working' in host.seen(id)[before + 2:], host.seen(id)
    print(f'PASS: "No" to Claude Code ends its turn, "Yes" does not ({size[0]} columns)', flush=True)


def refused_codex(host, size):
    """"No" ends the turn, however it is said; "Yes" does not."""
    id = host.start('codex', host.trusted, size)

    def question(word):
        host.type(id, f'please {word}')
        host.keys(id, ENTER)
        host.until(id, 'needs-you', word)
        wait_for(lambda: (host.said[id][-1][1] or {}).get('options'), 'the choices', host.process)
        return host.said[id][-1][1]

    def over(what):
        host.until(id, 'finished', what, seconds=5)
        time.sleep(3)
        assert host.status(id) == 'finished', (what, host.seen(id))

    prompt = question('run-it')
    assert [option['label'][:3] for option in prompt['options']] == ['Yes', 'Yes', 'No,'], prompt
    host.ask({'t': 'term.answer', 'terminal': id, 'prompt': prompt['id'], 'option': 2})
    over('"No" from another window')
    for keys, what in (['3'], 'its number'), (['n'], 'its letter'), ([DOWN, DOWN, ENTER], 'the arrows'), ([ESC], 'Esc'):
        question('run-it')
        host.keys(id, *keys)
        over(f'"No" with {what}')
    assert not (host.trusted/'made-by-codex').exists()
    # Refused, and the next message at once.
    question('run-it')
    host.keys(id, '3')
    # The model gets the refused prompt again with this one.
    run = Model.commands.pop('run-it')
    host.sent(id, 'go on, slow', 'a reply after "No"')
    host.until(id, 'working', 'the turn after "No"')
    time.sleep(3)
    assert host.status(id) == 'working', host.seen(id)
    host.until(id, 'finished', 'its end')
    Model.commands['run-it'] = run
    for number, answer in enumerate(('button', '1', 'y')):
        prompt = question(f'run-long-{number}')
        before = len(host.said[id])
        if answer == 'button':
            host.ask({'t': 'term.answer', 'terminal': id, 'prompt': prompt['id'], 'option': 0})
        else:
            host.keys(id, answer)
        made = host.trusted/f'made-long-{number}'
        wait_for(lambda: host.status(id) == 'working', 'the approved command', host.process)
        while not made.exists():
            assert set(host.seen(id)[before:]) <= {'needs-you', 'working'}, (answer, host.seen(id)[before:])
            time.sleep(.1)
        host.until(id, 'finished', 'the approved turn')
    print(f'PASS: "No" to Codex ends its turn, "Yes" does not ({size[0]} columns)', flush=True)


def stops_agent(host, size, agent, mark):
    """The Stop of the Conversation ends the turn that is meant, and nothing else."""
    id = host.start(agent, host.trusted, size)
    name = f'{agent}, {size[0]} columns'

    def working(what):
        host.until(id, 'working', f'{name}: {what}')
        time.sleep(1.2)

    host.sent(id, 'hello')
    host.until(id, 'finished', f'{name}: the first turn')
    time.sleep(.5)
    assert host.stop(id), f'{name}: an idle agent was stopped'

    # At once: Claude Code puts the message back into its input, where it would be in the way.
    host.sent(id, 'slow work\nof two lines')
    working('the turn')
    old = host.since[id]
    assert host.stop(id, old - 1), f'{name}: another turn was stopped'
    assert (why := host.stop(id)) is None, (name, why, host.seen(id))
    host.until(id, 'finished', f'{name}: the stopped turn', 3)
    time.sleep(1.5)
    assert host.status(id) == 'finished', (name, host.seen(id))
    host.sent(id, 'say this next', f'{name}: the next message', 4)
    # The turn before is finished too: the message itself says that this is the next one.
    said = wait_for(lambda: [line for line in host.conversation(id) if 'say this next' in line], f'{name}: the next message is kept', host.process)
    host.until(id, 'finished', f'{name}: the next turn')
    assert not any('of two lines' in line and 'say this next' in line for line in said), name

    # The turn of the message before is over: a Stop that was meant for it does nothing.
    host.sent(id, 'slow again')
    working('the turn after')
    assert host.stop(id, old), f'{name}: the wrong turn was stopped'
    # A message that waits is what the agent does next. That is a turn like any other.
    host.sent(id, 'slow, the second')
    host.sent(id, 'slow, the third', f'{name}: a third message')
    assert (why := host.stop(id)) is None, (name, why, host.seen(id))
    time.sleep(2.2)
    assert host.status(id) == 'working', (name, host.seen(id))
    host.until(id, 'finished', f'{name}: the messages that waited', 25)

    # A list over the input would only be closed by the key.
    host.sent(id, 'slow once more')
    working('the last turn')
    host.keys(id, '/mo')
    time.sleep(1)
    assert 'terminal' in (host.stop(id) or ''), f'{name}: over a list'
    host.until(id, 'finished', f'{name}: its end')
    host.keys(id, *'\x7f' * 3)
    time.sleep(1)

    # After an answer, the note is in the conversation. A command that runs ends too.
    host.sent(id, 'please run-it-long')
    host.until(id, 'needs-you', f'{name}: the question')
    wait_for(lambda: (host.said[id][-1][1] or {}).get('options'), f'{name}: its answers', host.process)
    assert host.stop(id), f'{name}: the question was answered'
    time.sleep(1)
    host.keys(id, '1' if agent == 'claude' else 'y')
    working('the command')
    before = sum(mark in line for line in host.conversation(id))
    assert (why := host.stop(id)) is None, (name, why, host.seen(id))
    host.until(id, 'finished', f'{name}: the stopped command', 4)
    wait_for(lambda: sum(mark in line for line in host.conversation(id)) > before, f'{name}: the note', host.process)
    time.sleep(1.5)
    assert host.status(id) == 'finished' and not (host.trusted/'made-too-long').exists(), name
    print(f'PASS: Stop ends what {agent} works on, and only that ({size[0]} columns)', flush=True)


def stops(host, size):
    stops_agent(host, size, 'claude', '[Request interrupted by user')


def stops_codex(host, size):
    stops_agent(host, size, 'codex', '"turn_aborted"')


def completions(host, size):
    """What a completion menu could take over is sent as written, once, and the next message goes out."""
    (host.trusted/'README.md').write_text('hello\n')

    for agent in 'claude', 'codex':
        id = host.start(agent, host.trusted, size)

        def prompt(text, what=None):
            asked = len(Model.prompts)
            host.sent(id, text, what)
            came(asked, text)
            said = [said for said in Model.prompts[asked:] if text in said]
            assert len(said) == 1, (text, Model.prompts[asked:])
            # Nothing was added to it.
            rest = said[0].split(text, 1)[1]
            assert not rest or rest[0].isspace(), (text, rest[:40])

        def came(asked, what):
            wait_for(lambda: len(Model.prompts) > asked, f'{what}: at the model', host.process)
            host.until(id, 'finished', what)
            time.sleep(1)

        def shows(words, start=0):
            wait_for(lambda: words in host.printed[id][start:], words, host.process)

        for text in ('what is in @README.md', 'read @README.md please', 'two lines\nwhat is in @README.md',
                     'look at @README.md\n@README.md', 'look at @no-such-file', 'what is @README.md?', 'use $review'):
            prompt(text)
        # A long line, whose last word a narrow window wraps.
        prompt('please look very carefully at the file that is called @README.md')
        # One that fills its row, so that the blank after it is wrapped, and its neighbours.
        for width in range(size[0] - 6, size[0] - 1):
            prompt('x ' * ((width - 10) // 2) + 'y' * ((width - 10) % 2) + '@README.md', f'{width} characters')
        # Both attach a picture whose path is all of the message, Claude Code also from a line of it.
        picture, spaced = host.trusted/'shot.png', host.trusted/'two words.png'
        for path in picture, spaced:
            path.write_bytes(PNG)
        for text in (f'{picture}', f'"{spaced}"', f'above\n{picture}\nbelow', f'{picture}\n{spaced}',
                     f'{picture} {picture}', f'look at {picture}'):
            asked = len(Model.prompts)
            host.sent(id, text, seconds=15)
            came(asked, text)
            assert len(Model.prompts) == asked + 1, (text, Model.prompts[asked:])
        # One of them is missing: nothing waits for it, and nobody's keys either.
        asked, start = len(Model.prompts), len(host.printed[id])
        reply = host.submit(id, f'{picture}\n{host.trusted}/missing.png')
        host.keys(id, 'Z')
        wait_for(lambda: b'Z' in host.printed[id][start:], 'a key typed meanwhile', host.process, seconds=4)
        host.keys(id, '\x7f')
        wait_for(lambda: host.reply(id, reply) in ('sent', 'unconfirmed'), 'the message', host.process)
        if host.reply(id, reply) == 'sent':
            came(asked, 'a picture that is missing')
        else:
            host.keys(id, '\x05', '\x15', '\x15', '\x15', pause=.4)
        prompt('the one after the pictures')
        if agent == 'claude':
            assert host.sessions[id], 'the session is known'
            before, start = host.sessions[id], len(host.printed[id])
            host.sent(id, '/clear')
            wait_for(lambda: host.sessions[id] not in (None, before), 'the new session', host.process)
            prompt('the first after clear')
            host.sent(id, '/rename river bank')
            shows(b'river', start)
            prompt('the one after rename')
            host.sent(id, '/frobnicate')
            shows(b'Unknown')
            prompt('the one after an unknown command')
        else:
            seen = len(host.said[id])
            host.sent(id, '/clear')
            time.sleep(2)
            assert 'working' not in host.seen(id)[seen:], ('no turn', host.seen(id)[seen:])
            prompt('the first after clear')
            asked = len(Model.prompts)
            host.sent(id, '/review the names')
            came(asked, 'the review')
            prompt('the one after review')
            # Codex leaves an unknown command where it was typed: nothing may be typed behind it.
            host.sent(id, '/frobnicate')
            time.sleep(1)
            asked = len(Model.prompts)
            reply = host.submit(id, 'the one after an unknown command')
            time.sleep(3)
            assert host.reply(id, reply) == 'queued', host.reply(id, reply)
            host.keys(id, '\x05', '\x15')
            wait_for(lambda: host.reply(id, reply) == 'sent', 'the reply after it', host.process)
            came(asked, 'the reply after it')
        # These list what can follow them, and Enter sends them as they are.
        lists = [('/config theme', b'theme'), ('!echo said-by-the-shell', b'said-by-the-shell')]
        if agent == 'codex':
            lists = [('/mcp', b'MCP Tools'), ('/goal', b'objective'), lists[1]]
        for text, shown in lists:
            start = len(host.printed[id])
            host.sent(id, text)
            if text == '/goal':
                # 0.180 first asks for a model that it knows, instead of the one of this test.
                wait_for(lambda: any(it in host.printed[id][start:] for it in (shown, b'Persistent Mode')), shown, host.process)
                if b'Persistent Mode' in host.printed[id][start:]:
                    host.keys(id, '\x1b')
            else:
                shows(shown, start)
            # Codex does not report the end of a shell command: the Host waits 3 s for that.
            time.sleep(1)
            wait_for(lambda: host.status(id) != 'working', f'the end of {text}', host.process, seconds=8)
            prompt(f'the one after {text.split()[0][1:]}')
        if agent == 'claude':
            host.sent(id, f'/add-dir {host.tmp}')
            shows(b'Adding')
            time.sleep(1)
            host.keys(id, ESC)
            prompt('the one after the folder')
        # What the command shows has the keys until it is closed.
        start = len(host.printed[id])
        host.sent(id, '/status')
        shows(b'Overview' if agent == 'codex' else b'Version', start)
        asked = len(Model.prompts)
        reply = host.submit(id, 'the one after status')
        time.sleep(3)
        assert host.reply(id, reply) == 'queued' and len(Model.prompts) == asked, host.reply(id, reply)
        assert host.status(id) != 'working', host.seen(id)
        host.keys(id, ESC)
        wait_for(lambda: host.reply(id, reply) == 'sent', 'the one after status', host.process)
        came(asked, 'the one after status')
        print(f'PASS: commands and names reach {agent} as written ({size[0]} columns)', flush=True)


def nothing_sent(host, size):
    id = host.start('codex', host.trusted, size)

    def quiet(what):
        time.sleep(1.5)
        assert 'working' not in host.seen(id)[start:], (what, host.seen(id))

    def turn(what):
        host.keys(id, ENTER)
        host.until(id, 'working', what)
        host.until(id, 'finished', what)

    start = 0
    host.keys(id, ENTER, ENTER)
    quiet('Enter on an empty prompt')
    host.type(id, '  ')
    host.keys(id, ENTER)
    quiet('Enter after blanks')
    host.type(id, 'a draft')
    time.sleep(.3)
    host.keys(id, *['\x7f'] * 9, pause=.03)
    time.sleep(1)
    host.keys(id, ENTER)
    quiet('Enter after a draft was deleted')
    host.type(id, 'slow question')
    turn('a prompt')
    start = len(host.said[id])
    host.keys(id, ENTER)
    quiet('Enter on an empty prompt after a turn')
    host.keys(id, UP)
    turn('an earlier prompt')
    host.keys(id, '\x1b[200~slow pasted question\x1b[201~', pause=1)
    turn('a pasted prompt')
    print(f'PASS: Codex works only when Enter sends something ({size[0]} columns)', flush=True)


def trusts(host, size):
    for agent, yes in ('claude', [DOWN, ENTER]), ('codex', [ENTER]):
        id = host.start(agent, host.unknown, size)
        assert host.status(id) == 'needs-you', (agent, host.seen(id))
        prompt = host.said[id][-1][1]
        assert prompt and not prompt['options'] and 'Trust this folder?' in prompt['text'], prompt
        host.keys(id, *yes)
        if WINDOWS and agent == 'codex':
            # It asks next how to set up its sandbox, once: as an administrator, or without.
            sandbox = lambda: 'Set up the Codex agent sandbox' in ((host.said[id][-1][1] or {}).get('text') or '')
            wait_for(sandbox, 'the question about the sandbox', host.process)
            assert host.status(id) == 'needs-you', host.said[id]
            host.keys(id, DOWN, ENTER)
        host.until(id, None, f'{agent} starts')
        time.sleep(6 if WINDOWS else 4)
        assert host.seen(id)[-1] is None and 'working' not in host.seen(id), (agent, host.seen(id))
        host.type(id, 'slow question')
        host.keys(id, ENTER)
        host.until(id, 'working', f'{agent} works')
        host.until(id, 'finished', f'{agent} finished')
        # The folder is known now.
        id = host.start(agent, host.unknown, size)
        assert host.seen(id) == [None], (agent, host.seen(id))
        print(f'PASS: the trust question of {agent} needs attention until it is answered ({size[0]} columns)', flush=True)


def done_alone(host, size):
    """What Codex runs without reporting its end is over when Codex says so."""
    id = host.start('codex', host.trusted, size)
    host.sent(id, 'hello')
    host.until(id, 'finished', 'a turn')
    time.sleep(5)
    assert host.seen(id).count('finished') == 1, host.seen(id)
    before = len(host.said[id])
    host.sent(id, '/compact')
    host.until(id, 'working', 'the summary')
    host.until(id, 'finished', 'its end')
    host.type(id, '!echo river')
    host.keys(id, ENTER)
    host.until(id, 'working', 'the command')
    host.until(id, 'finished', 'its end')
    time.sleep(4)
    assert host.seen(id)[before:] == ['working', 'finished'] * 2, host.seen(id)
    # A question refused with Esc is told once.
    host.type(id, 'please run-it')
    host.keys(id, ENTER)
    host.until(id, 'needs-you', 'the question')
    before = len(host.said[id])
    host.keys(id, ESC)
    host.until(id, 'finished', 'the refusal')
    time.sleep(4)
    # Codex works for a moment before it is idle.
    assert host.seen(id)[before:].count('finished') == 1 and host.status(id) == 'finished', host.seen(id)[before:]
    print(f'PASS: what Codex ends without a report is finished ({size[0]} columns)', flush=True)


def trusts_at_once(host, size):
    """Many starts at once: Codex may draw its composer before it asks."""
    ids = []
    for number in range(16):
        folder = host.tmp/f'unknown-{number}'
        folder.mkdir()
        sp.run(['git', 'init', '-q', str(folder)], check=True)
        ids.append(str(uuid.uuid4()))
        host.send({'t': 'term.open', 'id': 10**6 + number, 'spec': {
            'terminal': ids[-1], 'cwd': str(folder), 'agent': 'codex', 'shellMode': 'claude',
            'cols': size[0], 'rows': size[1], 'meta': {}}})
    asks = lambda id: host.said.get(id) and host.status(id) == 'needs-you' and host.said[id][-1][1]
    try:
        wait_for(lambda: all(map(asks, ids)), 'every trust question', host.process, seconds=40)
    finally:
        missed = [id for id in ids if not asks(id)]
        for id in ids:
            host.send({'t': 'term.close', 'terminal': id})
    assert not missed, missed
    print(f'PASS: {len(ids)} trust questions at once need attention ({size[0]} columns)', flush=True)


def shrinks(host, size):
    """Options that do not fit any more go away for everyone, and come back when they fit."""
    for agent, word in ('claude', 'touch shrunk'), ('codex', 'run-it'):
        id = host.start(agent, host.trusted, size)
        host.type(id, f'please {word}')
        host.keys(id, ENTER)
        options = lambda: (host.said[id][-1][1] or {}).get('options')
        wait_for(options, 'the question', host.process)
        for _ in range(3):
            before = host.said[id][-1][1]
            host.send({'t': 'term.resize', 'terminal': id, 'cols': size[0], 'rows': 4})
            wait_for(lambda: not options(), f'{agent}: the options go', host.process)
            time.sleep(1)
            assert not options() and host.status(id) == 'needs-you', host.said[id]
            host.send({'t': 'term.resize', 'terminal': id, 'cols': size[0], 'rows': size[1]})
            wait_for(options, f'{agent}: the options come back', host.process)
            time.sleep(1)
            now = host.said[id][-1][1]
            assert now['options'] == before['options'] and now['id'] > before['id'], (before, now)
        host.ask({'t': 'term.answer', 'terminal': id, 'prompt': now['id'], 'option': len(now['options']) - 1})
        host.until(id, 'finished', 'the refusal')
        print(f'PASS: {agent}: the options follow the size of the terminal ({size[0]} columns)', flush=True)


def replies(host, size):
    """`term.submit` types only into an empty composer. Whatever else has the keys keeps the reply back."""
    id = host.start('codex', host.trusted, size)

    def submit(text):
        return host.submit(id, text)

    def state(reply):
        return host.reply(id, reply)

    def sent(reply, text, what):
        wait_for(lambda: state(reply) == 'sent', what, host.process, seconds=10)
        wait_for(lambda: any(text in said for said in Model.prompts[-1:]), f'{what}: at the model', host.process)
        host.until(id, 'finished', what)

    def kept(reply, what):
        asked = len(Model.prompts)
        time.sleep(3)
        assert state(reply) == 'queued' and len(Model.prompts) == asked, (what, state(reply), Model.prompts[asked:])

    sent(submit('first reply'), 'first reply', 'a reply to an idle Codex')
    sent(submit('second\nreply, slow'), 'second\nreply, slow', 'a reply of two lines')
    host.type(id, 'a draft')
    reply = submit('not into the draft')
    kept(reply, 'a draft')
    host.keys(id, *['\x7f'] * 7, pause=.03)
    sent(reply, 'not into the draft', 'the reply after the draft')
    for keys, what in ('/', 'the commands'), ('@', 'the names'), ('?', 'the help'), ('!', 'the shell mode'):
        host.keys(id, keys)
        time.sleep(1)
        reply = submit(f'not into {what}')
        kept(reply, what)
        # The help closes with Esc alone, and it leaves the rest of the input alone.
        host.keys(id, ESC, *([] if keys == '?' else ['\x7f']), pause=.5)
        sent(reply, f'not into {what}', f'the reply after {what}')
    host.type(id, '/model')
    host.keys(id, ENTER)
    time.sleep(1)
    reply = submit('not into the models')
    kept(reply, 'the models')
    host.keys(id, ESC)
    sent(reply, 'not into the models', 'the reply after the models')
    # A question of Codex: refused at once, and one that waits comes back.
    host.type(id, 'please run-it')
    host.keys(id, ENTER)
    host.until(id, 'needs-you', 'the question')
    host.count += 1
    host.send({'t': 'term.submit', 'terminal': id, 'reply': str(uuid.uuid4()), 'text': 'y', 'id': host.count})
    answer = wait_for(lambda: host.answers.get(host.count), 'the refusal', host.process)
    assert 'ok' not in answer, answer
    time.sleep(2)
    assert not (host.trusted/'made-by-codex').exists(), 'a reply answered the question'
    host.keys(id, ESC)
    print(f'PASS: a reply reaches Codex only in its empty composer ({size[0]} columns)', flush=True)


def commands_agent(host, size, agent, end):
    """What one agent may run in another: the agent carries it out, and `wait` says so."""
    id = host.start(agent, host.trusted, size)

    def run(command, **more):
        sent = host.tool('ottiri_command', target=id, command=command, **more)
        assert sent['state'] == 'sent', (command, sent)
        done = host.tool('ottiri_wait', target=id, reply=sent['reply'], timeoutS=30)
        assert done['done'] and done['outcome'] == 'finished' and 'error' not in done, (command, done)

    host.sent(id, 'the first task')
    host.until(id, 'finished', 'the first task')
    wait_for(lambda: host.sessions[id], 'the session', host.process)
    first = host.sessions[id]
    assert not any(end in line for line in host.conversation(id))
    if agent == 'pi':
        # Too short for Pi, which the other agent hears at once.
        refused = host.tool('ottiri_command', error=True, target=id, command='compact')
        assert 'too short' in refused['message'], refused
        host.sent(id, 'the first task ' * 200)
        host.until(id, 'finished', 'a long turn')
        host.sent(id, 'and more')
        host.until(id, 'finished', 'a turn after it')
    run('compact', **({} if agent == 'codex' else {'keep': ('the first task ' * 34)[:500].strip()}))
    assert any(end in line for line in host.conversation(id)), 'not compacted'
    # It is free again: no turn that never ends.
    host.until(id, 'finished', 'after the compaction')
    run('new-session')
    host.until(id, 'finished', 'after the new session')
    host.sent(id, 'the next task')
    wait_for(lambda: 'the next task' in Model.prompts[-1], 'the next task at the model', host.process)
    assert 'the first task' not in Model.asked, 'the new session knows the old one'
    host.until(id, 'finished', 'the next task')
    wait_for(lambda: host.sessions[id] != first, 'the new session is followed', host.process)
    print(f'PASS: another agent compacts {agent} and gives it a new session ({size[0]} columns)', flush=True)


def commands(host, size):
    commands_agent(host, size, 'claude', 'isCompactSummary')


def commands_codex(host, size):
    commands_agent(host, size, 'codex', '"type":"compacted"')


def commands_pi(host, size):
    commands_agent(host, size, 'pi', '"type":"compaction"')


def talks_pi(host, size):
    """Pi takes what a person sends from the Conversation, and ends only the turn that is meant."""
    prompts = host.tmp/'home/.pi/agent/prompts'
    prompts.mkdir(parents=True, exist_ok=True)
    (prompts/'tidy.md').write_text('---\ndescription: Tidies a folder\n---\nPlease tidy up the folder $1 now\n')
    picture = host.trusted/'shot.png'
    picture.write_bytes(PNG)
    id = host.start('pi', host.trusted, size)
    name = f'pi, {size[0]} columns'

    def sent(text, at_model=None, **more):
        asked, reply = len(Model.prompts), str(uuid.uuid4())
        host.ask({'t': 'term.submit', 'terminal': id, 'reply': reply, 'text': text} | more)
        wait_for(lambda: host.reply(id, reply) == 'sent', f'{name}: {text}', host.process)
        if at_model != '':
            wait_for(lambda: any((at_model or text) in one for one in Model.prompts[asked:]), f'{name}: {text}: at the model', host.process)
        return reply

    def over(what, seconds=15):
        host.until(id, 'finished', f'{name}: {what}', seconds)

    sent('hello')
    over('the first turn')
    assert host.stop(id), f'{name}: an idle agent was stopped'
    host.ask({'t': 'term.commands', 'terminal': id})
    listed = {one['text']: one['about'] for one in host.answers[host.count]['ok']}
    assert listed.get('/tidy') == 'Tidies a folder' and {'/new', '/compact'} <= set(listed) and '/ottiri-new' not in listed, listed
    sent('/tidy src', 'Please tidy up the folder src now')
    over('a template')
    sent('/etc/hosts looks odd')
    over('a path')
    host.ask({'t': 'call', 'method': 'save_dropped_file', 'params': {'bytesBase64': base64.b64encode(PNG).decode(), 'name': 'shot.png'}})
    dropped = host.answers[host.count]['ok']
    sent('look at this', files=[dropped])
    over('a picture')
    assert any('"type":"image"' in line and 'look at this' in line for line in host.conversation(id)), f'{name}: no picture'

    sent('slow work', '')
    host.until(id, 'working', f'{name}: the turn')
    old = host.since[id]
    assert host.stop(id, old - 1), f'{name}: another turn was stopped'
    time.sleep(1)
    assert (why := host.stop(id)) is None, (name, why, host.seen(id))
    over('the stopped turn', 3)
    time.sleep(1.5)
    assert host.status(id) == 'finished', (name, host.seen(id))
    # A draft in Pi's own input stays there.
    host.type(id, 'a draft')
    sent('say this next')
    over('the next turn')
    sent('slow again', '')
    host.until(id, 'working', f'{name}: the turn after')
    assert host.stop(id, old), f'{name}: the wrong turn was stopped'
    sent('this while it works')
    over('the message that came while it worked', 30)
    wait_for(lambda: any('this while it works' in line for line in host.conversation(id)), f'{name}: it is kept', host.process)

    first = host.sessions[id]
    sent('/new', '')
    wait_for(lambda: host.sessions[id] != first, f'{name}: the new session', host.process)
    sent('the first of the new one')
    over('the new session')
    assert 'say this next' not in Model.asked, f'{name}: the new session knows the old one'
    print(f'PASS: Pi takes messages, pictures and commands, and stops ({size[0]} columns)', flush=True)


def background(host, size):
    """What Claude leaves running: it works until a task is over, a server stays on, and nothing outlives the Terminal."""
    id = host.start('claude', host.trusted, size)
    shown = host.background

    def turn(word):
        host.submit(id, f'please {word}')
        host.until(id, 'needs-you', f'the question about {word}')
        host.keys(id, ENTER)

    def alive():
        with socket.socket() as probe:
            return probe.connect_ex(('127.0.0.1', port)) == 0

    turn('leave-a-task')
    wait_for(lambda: shown.get(id), 'the task is shown', host.process)
    assert shown[id] == {'works': True, 'label': 'make-something.py', 'more': 0}, shown[id]
    host.until(id, 'finished', 'after the task', seconds=40)
    assert 'finished' not in host.seen(id)[:-1], host.seen(id)
    assert (host.trusted/'made-behind').exists(), 'finished before its task was'
    # What it is called says nothing. Its port does.
    turn('leave-a-server')
    port = int(wait_for(lambda: (host.trusted/'port').exists() and (host.trusted/'port').read_text(), 'the port', host.process))
    host.until(id, 'finished', 'with a server that stays on', seconds=60)
    assert shown[id] == {'works': False, 'label': 'open-something.py', 'more': 0}, shown[id]
    assert alive(), 'the server has ended'
    host.ask({'t': 'term.close', 'terminal': id})
    wait_for(lambda: not alive(), 'the server ends with its Terminal', host.process, seconds=20)
    print(f'PASS: Claude waits for its tasks and not for its servers ({size[0]} columns)', flush=True)


def tools_agent(host, size, agent):
    """Ottiri's own tools know their agent, and a link that its programs open goes to the window."""
    id = host.start(agent, host.trusted, size)

    def turn(word):
        since = len(Model.prompts)
        host.submit(id, f'please {word} for {agent}')
        wait_for(lambda: len(Model.prompts) > since, f'{agent} asks the model', host.process, seconds=20)
        # A command can need a yes.
        wait_for(lambda: host.status(id) in ('finished', 'needs-you'), f'{agent}: {word}', host.process, seconds=20)
        if host.status(id) == 'needs-you':
            # The hook comes before the question is on the screen.
            time.sleep(1.5)
            host.keys(id, ENTER)
        host.until(id, 'finished', f'{agent} has done: {word}')

    turn('who-am-i')
    assert id in Model.asked, 'the tool does not know its Terminal'
    turn('make-a-page')
    artifacts = host.info[id].get('artifacts')
    assert artifacts and artifacts[0]['title'] == 'The plan', artifacts
    host.ask({'t': 'term.attended', 'terminals': [id], 'ttlMs': 60_000, 'attendant': str(uuid.uuid4())})
    turn('open-a-link')
    wait_for(lambda: LINK in host.links, f'the link of {agent}', host.process)
    host.links.clear()
    print(f'PASS: {agent} knows itself, makes an Artifact and opens a link ({size[0]} columns)', flush=True)


LINK = 'https://example.com/a?b=1&c=%20d'


def tools(host, size):
    tools_agent(host, size, 'claude')


def tools_codex(host, size):
    tools_agent(host, size, 'codex')


def tools_pi(host, size):
    tools_agent(host, size, 'pi')


def opens(host, size):
    """An agent with Control opens another one, writes to it and closes it."""
    if sys.platform == 'darwin':
        return print('SKIP: a Mac names no person at the socket, so only the window can give Control')
    id = host.start('claude', host.trusted, size)
    host.ask({'t': 'term.rights', 'terminal': id, 'change': {'op': 'control', 'on': True}})

    def turn(name, **given):
        before, turns = set(host.info), len(host.said[id])
        Model.commands = {'use-control': (f'ottiri_{name}', given)}
        host.submit(id, f'please use-control to {name}')
        wait_for(lambda: len(host.said[id]) > turns, name, host.process)
        host.until(id, 'finished', f'{name} is done', seconds=60)
        assert '\\"code\\"' not in Model.results[-1], (name, given, Model.results[-1])
        return set(host.info) - before

    for agent in 'claude', 'codex', 'pi':
        other, = turn('open', project=str(host.trusted), agent=agent, firstMessage=f'the first words for {agent}')
        for words in 'the first', 'more':
            if words == 'more':
                turn('send', target=other, text=f'more words for {agent}')
            wait_for(lambda: any(f'{words} words for {agent}' in one for one in Model.prompts), f'{agent} gets {words} words',
                     host.process, seconds=30)
            host.until(other, 'finished', f'{agent} is done with {words}')
        turn('close', terminal=other)
        wait_for(lambda: other not in host.listed, f'{agent} is closed', host.process)
    print(f'PASS: an agent opens others, writes to them and closes them ({size[0]} columns)', flush=True)


def around(host, size):
    """A message reaches Claude Code whatever its status line says: here what a question or a dialog would."""
    settings = host.tmp/'home/.claude/settings.json'
    kept = settings.read_text()
    said = 'main: 2 files changed, commit? [y/N]  Esc to cancel:'
    (host.tmp/'line.py').write_text(f'print({said!r})')
    line = f'"{Path(sys.executable).as_posix()}" "{(host.tmp/"line.py").as_posix()}"'
    settings.write_text(json.dumps(json.loads(kept) | {'statusLine': {'type': 'command', 'command': line}}))
    try:
        id = host.start('claude', host.trusted, size)
        wait_for(lambda: b'2 files changed' in re.sub(rb'\x1b\[[0-9]*C', b' ', bytes(host.printed[id])), 'the status line', host.process)
        host.sent(id, 'an idle one', 'a message to an idle Claude')
        host.until(id, 'finished', 'the first answer')
        host.sent(id, 'see /tmp/some/file and ask @rea about it, slow', 'a message with a path and a name')
        host.until(id, 'working', 'the slow answer')
        host.sent(id, 'one while it works', 'a message to a working Claude')
        host.until(id, 'finished', 'the last answer', seconds=30)
        # It can finish the slow answer first.
        wait_for(lambda: any('one while it works' in text for text in Model.prompts), 'the last message', host.process)
    finally:
        settings.write_text(kept)
    print(f'PASS: a message reaches Claude with an unknown status line ({size[0]} columns)', flush=True)


PARTS = around, background, opens, tools, tools_codex, tools_pi, refused, refused_codex, stops, stops_codex, nothing_sent, done_alone, trusts, trusts_at_once, shrinks, replies, completions, commands, commands_codex, commands_pi, talks_pi


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--only', choices=[part.__name__ for part in PARTS])
    parser.add_argument('--raw', type=Path, help='keep what the agents printed here')
    args = parser.parse_args()
    for size in (100, 30), (60, 40):
        with tempfile.TemporaryDirectory(prefix='o1-', dir=None if WINDOWS else Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
            host = Host(Path(tmp), args.daemon.resolve(strict=True))
            # Codex runs them in PowerShell on Windows.
            count = 'sleep 9' if WINDOWS else 'for n in 1 2 3 4 5 6 7 8 9; do sleep 1; done'
            python = Path(sys.executable).as_posix()
            left = {'leave-a-task': 'make-something', 'leave-a-server': 'open-something'}
            (host.trusted/'make-something.py').write_text('import time; time.sleep(12); open("made-behind", "w")')
            (host.trusted/'open-something.py').write_text(
                'import socket, time; it = socket.create_server(("127.0.0.1", 0)); '
                'open("port", "w").write(str(it.getsockname()[1])); time.sleep(1000)')
            page = host.trusted/'page'
            page.mkdir()
            (page/'index.html').write_text('<!doctype html><title>A plan</title><h1>Plan</h1>')
            # As most programs open a link. PowerShell starts a quoted program with `&` only.
            link = f'"{python}" -m webbrowser "{LINK}"'
            commands = {'who-am-i': ('ottiri_whoami', {}),
                              'make-a-page': ('ottiri_artifact_publish', {'path': str(page), 'title': 'The plan'}),
                              'open-a-link for codex': f'& {link}' if WINDOWS else link,
                              'open-a-link': ('ash', {'command': link, 'description': 'Open it'}),
                              **{word: ('Bash', {'command': f'"{python}" {name}.py 2>/dev/null', 'description': 'Leave it',
                                                 'run_in_background': True}) for word, name in left.items()},
                              'run-it-long': f'{count}; touch made-too-long', 'run-it': 'touch made-by-codex',
                              **{f'run-long-{n}': f'sleep 6; touch made-long-{n}' for n in range(3)},
                              'new-file': ('Write', {'file_path': str(host.trusted/'never-made'), 'content': 'x'}),
                              'web-page': ('WebFetch', {'url': 'http://127.0.0.1:9/', 'prompt': 'x'})}
            try:
                for part in PARTS:
                    if args.only in (None, part.__name__):
                        Model.commands = dict(commands)
                        part(host, size)
            finally:
                host.close(args.raw)


if __name__ == '__main__':
    main()
