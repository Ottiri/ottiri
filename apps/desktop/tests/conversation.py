"""The Conversation of real Claude, Codex and Pi sessions, with a synthetic home and a model server
on this machine. The same session is read and answered in both views, and nothing that was
written here may be typed twice or into another session.
"""
import argparse
import json
import os
import signal
import struct
import subprocess as sp
import tempfile
import threading
import time
import uuid
from http.server import ThreadingHTTPServer
from pathlib import Path

from agents import Model, configure, reported
from endpoint import connect
from pair import stop, wait_for
from ring import add_ssh, over_ssh
from workspace import WINDOWS, Desk, cpu_seconds, folders, pause

MARKDOWN = '''# What I found

The **reconnect** logic is in `src/link.rs`. See [the notes](https://example.test/notes).

1. Read the *old* state
2. Write the new one
   - only when it changed

```rust
fn reconnect(link: &Link) -> bool {
    link.closed() && link.age() > LIMIT
}
```

> It worked before.

| Case | Result |
|---|---|
| closed | tried again |
| open | left alone |

<script>alert(1)</script>'''


class Sessions:
    """Agent sessions of one desk in one project, and the questions both Conversation tests ask."""

    def __init__(self, desk, project, answers=None, commands=None):
        self.desk, self.project = desk, project
        self.server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()
        Model.prompts, Model.answers, Model.commands = [], answers or {}, commands or {}
        desk.env |= configure(desk.tmp/'home', project, self.server.server_port)
        # Codex's status row is known by a model name with a digit, as real ones have.
        config = desk.tmp/'home/.codex/config.toml'
        config.write_text(config.read_text().replace('model = "mock"', 'model = "mock-1"'))
        desk.command.insert(1, '--user-shell-env')
        self.file = desk.profile/'xdg/config/conversations.json'

    def info(self, id):
        return next(info for info in reported(self.desk) if info['terminal'] == id)

    def kept(self, id):
        try:
            entries = json.loads(self.file.read_text())
        except FileNotFoundError:
            entries = []
        except PermissionError: # Windows, in the moment in which the window replaces it.
            time.sleep(.05)
            return self.kept(id)
        return next((entry for entry in entries if entry['terminal'] == id), {})

    def until(self, check, what, seconds=25):
        return wait_for(check, what, self.desk.window, seconds=seconds)

    def stands(self, id):
        return [reply['stand'] for reply in self.kept(id).get('replies', [])]

    def begin(self, tabs, project=None):
        desk = self.desk
        before = {info['terminal'] for info in reported(desk)}
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project or self.project)
        desk.xd('sleep', 1, 'key', *['Tab'] * (tabs + 1), 'space', 'Return')
        self.until(lambda: len(reported(desk)) == len(before) + 1, 'new session')
        if tabs == 4 and WINDOWS:
            # Git Bash can mix up what is typed while it starts, without Ottiri too.
            time.sleep(4)
        return next(info for info in reported(desk) if info['terminal'] not in before)['terminal']

    def switch(self):
        self.desk.xd('key', 'ctrl+shift+m', 'sleep', '.6')

    def prompts(self, text):
        return sum(text in prompt for prompt in Model.prompts)

    def finished(self, id, text, count=1):
        self.until(lambda: self.prompts(text) == count, f'the model gets "{text}"')
        self.until(lambda: self.info(id).get('agentStatus') == 'finished', f'the answer to "{text}"')

    def draft(self, id, text):
        self.until(lambda: self.kept(id).get('draft', '') == text, f'the draft "{text}" is saved')

    def prompt(self, id, text):
        self.until(lambda: text in (self.info(id).get('permissionPrompt') or {}).get('text', ''), f'the prompt for {text}')
        time.sleep(1.2)


def conversation(desk):
    project, = folders(desk.tmp, 'riverbank')
    talks = Sessions(desk, project, {'markdown': MARKDOWN, 'detailed summary': '<summary>What-was-kept</summary>'}, {'lookaround with pi': ('ash', {'command': 'echo one; echo two'}), 'lookaround': 'echo one; echo two', 'codexmakes': 'touch made-by-codex'})
    info, kept, until, stands, begin = talks.info, talks.kept, talks.until, talks.stands, talks.begin
    switch, prompts, finished, draft, prompt = talks.switch, talks.prompts, talks.finished, talks.draft, talks.prompt
    file = talks.file
    desk.open()

    def host(message):
        """Another client of the Host."""
        with connect(desk.profile/'xdg/runtime/ottirid.sock', 10) as link:
            for part in ({'t': 'hello', 'protocol': {'min': 1, 'max': 1}, 'version': 'test', 'capabilities': []}, message):
                body = json.dumps(part).encode()
                link.sendall(struct.pack('>IB', len(body) + 1, 0) + body)
            time.sleep(1)

    claude = begin(1)
    time.sleep(5)
    pid = info(claude)['pid']
    switch()
    desk.shot('claude-empty')
    until(lambda: kept(claude).get('chosen'), 'the choice is saved')
    desk.submit('please explain in markdown')
    desk.shot('claude-sent')
    finished(claude, 'explain in markdown')
    time.sleep(1.5)
    desk.shot('claude-markdown')
    print('PASS: a message from the Conversation reaches Claude once, and its answer is shown')

    desk.submit('lookaround')
    until(lambda: prompts('lookaround') == 1 and info(claude).get('agentStatus') == 'finished', 'the command')
    time.sleep(1.5)
    desk.shot('claude-tool')
    before = desk.ink(500, 190, 800, 540)
    desk.click(*TOOL)
    desk.shot('claude-tool-open')
    desk.click(*NEWEST)
    desk.shot('claude-tool-end')
    assert abs(desk.ink(500, 190, 800, 540) - before) > 500, 'the call does not open'
    desk.click(861, 827)
    print('PASS: a tool call is one line that opens')

    # The same process, its history and the draft in both views.
    desk.xd('type', '--delay', 8, '--', 'half a thought')
    switch()
    desk.shot('claude-terminal')
    desk.submit('typed in the terminal')
    finished(claude, 'typed in the terminal')
    switch()
    time.sleep(1)
    desk.shot('claude-back')
    draft(claude, 'half a thought')
    assert not prompts('half a thought') and info(claude)['pid'] == pid
    desk.xd('type', '--delay', 8, '--', ' ends')
    desk.xd('key', 'shift+Return')
    desk.submit('on two lines')
    finished(claude, 'half a thought ends\non two lines')
    draft(claude, '')
    print('PASS: both views show one process and one history, and the draft waits')

    # A question of the agent. What is typed meanwhile stays a draft.
    desk.submit('please touch made-here')
    prompt(claude, 'touch made-here')
    desk.shot('claude-asks')
    desk.submit('not now')
    time.sleep(1)
    assert not prompts('not now') and not (project/'made-here').exists()
    desk.click(*YES)
    until((project/'made-here').exists, 'the command approved in the Conversation')
    until(lambda: info(claude).get('agentStatus') == 'finished', 'the end of the command')
    desk.xd('sleep', 1, 'key', 'Return')
    finished(claude, 'not now')
    print('PASS: a prompt is answered in the Conversation, and the draft is sent after it')

    desk.submit('please touch made-elsewhere')
    prompt(claude, 'touch made-elsewhere')
    host({'t': 'term.answer', 'id': 5, 'terminal': claude, 'prompt': info(claude)['permissionPrompt']['id'], 'option': 0})
    until((project/'made-elsewhere').exists, 'the command approved by another client')
    until(lambda: info(claude).get('agentStatus') == 'finished', 'the end of the command')
    desk.click(*YES)
    desk.click(861, 827)
    desk.submit('after the other client')
    finished(claude, 'after the other client')
    print('PASS: a prompt that another client answers goes away')

    # Claude is busy: what was written waits, and can be taken back.
    desk.submit('slow one')
    until(lambda: info(claude).get('agentStatus') == 'working', 'work')
    desk.submit('written meanwhile')
    desk.shot('claude-waits')
    finished(claude, 'written meanwhile')
    print('PASS: a message for a busy agent arrives once')

    # Stop beside the box ends what it works on. The status says so at once.
    def stopped(id, spot, name):
        until(lambda: info(id).get('agentStatus') == 'working', 'work')
        time.sleep(1.2)
        desk.shot(f'{name}-works')
        desk.click(*spot)
        desk.xd('sleep', '.05')
        desk.shot(f'{name}-stopping')
        until(lambda: info(id).get('agentStatus') == 'finished', 'the stopped turn', 3)
        time.sleep(1.5)
        desk.shot(f'{name}-stopped')
        assert info(id)['agentStatus'] == 'finished' and not kept(id).get('replies')

    desk.submit('slow, to be stopped')
    stopped(claude, STOP, 'claude')
    desk.submit('after the stop')
    finished(claude, 'after the stop')
    print('PASS: Stop ends the turn of Claude, and the next message is a new one')

    # A menu that is open in the terminal does not get it. The words were said before:
    # the older message, which each switch loads anew, is not this one.
    words = 'after the other client'
    said = prompts(words)
    switch()
    desk.xd('type', '--delay', 8, '--', '/hel')
    time.sleep(1)
    switch()
    desk.submit(words)
    until(lambda: stands(claude) == ['queued'], 'it waits')
    for _ in range(2):
        switch()
        switch()
        time.sleep(1.5)
        assert stands(claude) == ['queued'], 'an older message was taken for this one'
    desk.shot('claude-queued')
    written = file.stat().st_mtime_ns
    time.sleep(3)
    assert written == file.stat().st_mtime_ns, 'it is written again without a change'
    desk.click(*TAKE_BACK)
    # At once: a while later the Host gives it back by itself.
    until(lambda: kept(claude).get('draft', '') == words, 'the text is taken back', 3)
    assert not kept(claude)['replies'] and prompts(words) == said
    desk.shot('claude-taken-back')
    desk.xd('key', 'ctrl+a', 'BackSpace')
    switch()
    desk.xd('key', *['BackSpace'] * len('/hel'))
    switch()
    print('PASS: a message that waits is taken back into the draft')

    # A new conversation in the same session replaces what is shown.
    session = info(claude)['spec']['sessionId']
    switch()
    desk.xd('type', '--delay', 20, '--', '/clear')
    desk.xd('sleep', '.5', 'key', 'Return')
    until(lambda: info(claude)['spec'].get('sessionId') != session, 'another session')
    switch()
    time.sleep(1)
    desk.shot('claude-cleared')
    desk.submit('first after clearing')
    finished(claude, 'first after clearing')
    time.sleep(1)
    desk.shot('claude-relinked')
    print('PASS: the Conversation follows the session that Claude links')

    # Claude writes the summary as a message of the person. It is one quiet line that opens.
    switch()
    desk.xd('type', '--delay', 20, '--', '/compact')
    desk.xd('sleep', '.5', 'key', 'Return')
    time.sleep(4)
    switch()
    time.sleep(1)
    desk.shot('claude-compacted')
    before = desk.ink(500, 440, 730, 340)
    desk.click(*COMPACTED)
    time.sleep(.5)
    desk.shot('claude-compacted-open')
    assert abs(desk.ink(500, 440, 730, 340) - before) > 500, 'the summary does not open'
    desk.click(*COMPACTED)
    desk.click(861, 827)
    desk.submit('after compacting')
    finished(claude, 'after compacting')
    print('PASS: a compaction is a line that opens, and nobody said it')

    # Codex keeps its file only from the first turn.
    codex = begin(2)
    time.sleep(5)
    desk.shot('codex-terminal')
    assert not kept(codex).get('chosen'), 'the Terminal comes first'
    switch()
    time.sleep(.5)
    desk.shot('codex-empty')
    switch()
    desk.xd('type', '--delay', 8, '--', 'hello codex')
    # It takes keys that come fast for a paste.
    desk.xd('sleep', '.6', 'key', 'Return')
    finished(codex, 'hello codex')
    switch()
    time.sleep(1)
    desk.shot('codex-said')
    desk.submit('reply to codex')
    finished(codex, 'reply to codex')
    time.sleep(1)
    desk.shot('codex-replied')
    desk.submit('slow, to be stopped too')
    stopped(codex, STOP, 'codex')
    desk.submit('please codexmakes')
    prompt(codex, 'touch made-by-codex')
    until(lambda: len(info(codex)['permissionPrompt'].get('options', [])) > 1, 'the answers')
    desk.shot('codex-asks')
    host({'t': 'term.answer', 'id': 6, 'terminal': codex, 'prompt': info(codex)['permissionPrompt']['id'],
          'option': len(info(codex)['permissionPrompt']['options']) - 1})
    until(lambda: info(codex).get('agentStatus') == 'finished', 'the end after "No"')
    time.sleep(1.5)
    desk.shot('codex-refused')
    assert not (project/'made-by-codex').exists()
    print('PASS: Stop ends the turn of Codex, and a "No" leaves a trace')
    desk.xd('type', '--delay', 8, '--', 'only for codex')
    desk.xd('key', 'ctrl+Page_Up', 'sleep', '.5')
    desk.xd('type', '--delay', 8, '--', 'only for claude')
    draft(codex, 'only for codex')
    draft(claude, 'only for claude')
    desk.shot('claude-draft')
    print('PASS: Codex starts empty, shows its first turn and takes a reply; each session has its own draft')

    # The window goes and comes back.
    stop(desk.window)
    desk.open()
    time.sleep(2)
    desk.shot('reopened')
    desk.xd('key', 'Return')
    finished(claude, 'only for claude')
    assert not prompts('only for codex') and info(claude)['pid'] == pid
    draft(codex, 'only for codex')
    print('PASS: the view and the drafts survive a new window')

    # The Host stops answering after the message left. Nobody may send it a second time.
    until(lambda: not kept(claude).get('replies'), 'the message before is settled')
    process = desk.host_pid()
    pause(process)
    desk.submit('perhaps lost')
    try:
        until(lambda: stands(claude) == ['unsure'], 'the doubt', 45)
        time.sleep(1)
        desk.shot('unsure')
    finally:
        pause(process, False)
    finished(claude, 'perhaps lost')
    until(lambda: not kept(claude).get('replies'), 'the message is found again')
    time.sleep(5)
    assert prompts('perhaps lost') == 1, 'sent twice'
    desk.shot('sure-again')
    print('PASS: a message in doubt is asked about and never sent again')

    # Pi takes everything through its extension.
    pi = begin(3)
    time.sleep(5)
    switch()
    desk.submit('please explain in markdown to pi')
    finished(pi, 'markdown to pi')
    time.sleep(1.5)
    desk.shot('pi')
    desk.submit('lookaround with pi')
    until(lambda: prompts('lookaround with pi') == 1 and info(pi).get('agentStatus') == 'finished', 'the command of Pi')
    time.sleep(1.5)
    desk.shot('pi-tool')
    desk.submit('slow, pi has to stop')
    stopped(pi, STOP, 'pi')
    desk.submit('after the stop of pi')
    finished(pi, 'after the stop of pi')
    desk.xd('type', '--delay', 30, '--', '/')
    time.sleep(1.5)
    desk.shot('pi-commands')
    # What this one opens is on Pi's own screen.
    desk.submit('mcp ')
    until(lambda: not kept(pi).get('chosen'), 'the Terminal is shown')
    time.sleep(1.5)
    desk.shot('pi-mcp')
    desk.xd('key', 'Escape', 'sleep', '.5')
    switch()
    session = info(pi)['spec'].get('sessionId')
    desk.submit('/new ')
    until(lambda: info(pi)['spec'].get('sessionId') != session, 'the new session of Pi')
    desk.submit('the first of the new one')
    finished(pi, 'the first of the new one')
    time.sleep(1.5)
    desk.shot('pi-new')
    assert not kept(pi).get('replies')
    print('PASS: Pi is read and answered, stops and starts a new session')

    # A shell has no conversation. The keys belong to the terminal.
    shell = begin(4)
    time.sleep(1)
    switch()
    desk.shot('shell')
    desk.submit(f'touch {project}/from-shell')
    until((project/'from-shell').exists, 'the shell gets the keys')
    assert not kept(shell)
    print('PASS: a shell shows only the Terminal')

    # The Host restarts. Claude continues its session, and so does the Conversation.
    desk.xd('key', *['ctrl+Page_Up'] * 3, 'sleep', '1')
    desk.xd('type', '--delay', 8, '--', 'after the restart')
    draft(claude, 'after the restart')
    desk.signal_host(signal.SIGTERM)
    time.sleep(3)
    desk.shot('offline')
    again = []

    def serve():
        again.append(sp.Popen([str(desk.daemon), *desk.command[1:], 'serve'], env=desk.env, cwd=desk.tmp,
                              stdout=sp.DEVNULL, stderr=sp.DEVNULL))
        time.sleep(8)

    try:
        serve()
        desk.shot('restarted')
        assert info(claude)['pid'] != pid
        desk.xd('key', 'Return')
        finished(claude, 'after the restart')
        time.sleep(1)
        desk.shot('after-restart')
        print('PASS: a Host restart keeps the Conversation and its draft')

        # The Host dies with a message that it may have read. The next one does not know it.
        pause(again[-1].pid)
        desk.submit('never arrived')
        time.sleep(1.5)
        again[-1].kill()
        again[-1].wait()
        serve()
        until(lambda: stands(claude) == ['lost'], 'the Host does not know the message', 45)
        time.sleep(3)
        desk.shot('lost')
        assert not prompts('never arrived'), 'sent by itself'
        desk.click(*USE_AGAIN)
        draft(claude, 'never arrived')
        desk.xd('key', 'Return')
        finished(claude, 'never arrived')
        print('PASS: a message that the Host lost waits for a decision')

        desk.xd('windowsize', '--sync', desk.windows()[0], 720, 560)
        time.sleep(1)
        desk.shot('small')
        desk.submit('please touch made-small')
        prompt(claude, 'touch made-small')
        desk.shot('small-asks')
        desk.click(*SMALL_YES)
        until((project/'made-small').exists, 'the command approved in a small window')
        until(lambda: info(claude).get('agentStatus') == 'finished', 'the end of the command')
        print('PASS: a prompt is answered in a small window')
        desk.submit('slow, in a small window')
        stopped(claude, SMALL_STOP, 'small')
        print('PASS: Stop works in a small window')

        # A long conversation. The window gets its last part, and more only when it is wanted.
        desk.xd('windowsize', '--sync', desk.windows()[0], 1440, 900)
        session = info(claude)['spec']['sessionId']
        history, = (desk.tmp/'home/.claude/projects').glob(f'*/{session}.jsonl')
        line = next(line for line in map(json.loads, history.read_text().splitlines()) if line['type'] == 'assistant')
        with history.open('a') as out:
            for n in range(3000):
                content = [{'type': 'text', 'text': f'**Note** passage-{n:04d}\n\n' + 'Some words to read. ' * 30}]
                out.write(json.dumps(line | {'uuid': str(uuid.uuid4()), 'message': line['message'] | {
                    'id': f'msg_long{n}', 'content': content}}) + '\n')
        desk.says('passage-2999')
        time.sleep(3)
        desk.shot('long')
        stop(desk.window)
        desk.open()
        desk.says('passage-2999')
        used = lambda: cpu_seconds(desk.window.pid) * 100
        time.sleep(2)
        before = used()
        time.sleep(5)
        idle = used() - before
        desk.xd('key', *['Prior'] * 30)
        time.sleep(1)
        print('CPU ticks: idle 5 s', idle, 'and 30 pages', used() - before - idle)
        assert idle < 50, 'it draws without a reason'
        desk.xd('key', *['Prior'] * 40)
        time.sleep(.5)
        desk.shot('long-start')
        desk.click(*EARLIER)
        desk.says('passage-2920')
        time.sleep(.5)
        desk.shot('long-earlier')
        print('PASS: earlier messages are loaded when they are wanted')
    finally:
        for host in again:
            stop(host)


def over_ssh_too(tmp, viewer, daemon, shots):
    """The agent runs on another computer that is reached over (a fake) SSH."""
    desks = []
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        for name in ('one', 'two'):
            (tmp/name).mkdir(mode=0o700)
            desks.append(Desk(tmp/name, viewer, daemon, shots))
        one, two = desks
        project, = folders(two.tmp, 'riverbank')
        over_ssh(tmp, one, two)
        two.env |= configure(two.tmp/'home', project, server.server_port)
        two.command.insert(1, '--user-shell-env')
        two.open()
        near, = folders(one.tmp, 'beacon')
        talks = Sessions(one, near)
        one.open()
        talks.begin(1)
        one.xd('sleep', 5, 'key', 'ctrl+shift+m', 'sleep', 1)
        one.submit('said nearby')
        talks.until(lambda: talks.prompts('said nearby') == 1, 'the message on this computer')
        add_ssh(one, 'two')
        # A computer that is not online yet cannot be chosen.
        wait_for((tmp/'links-two').exists, 'the link to the other computer', one.window)
        one.xd('sleep', 5, 'key', 'Escape', 'key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'shift+Tab', 'space',
               'sleep', '.3', 'key', 'ctrl+a')
        one.xd('type', '--delay', 8, '--', project)
        one.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'Return')
        wait_for(lambda: reported(two), 'the agent on the other computer', one.window)
        one.xd('sleep', 5, 'key', 'ctrl+shift+m', 'sleep', 1)
        one.submit('said over SSH')
        wait_for(lambda: sum('said over SSH' in prompt for prompt in Model.prompts) == 1, 'the message', one.window)
        wait_for(lambda: reported(two)[0].get('agentStatus') == 'finished', 'the answer', one.window)
        time.sleep(1.5)
        one.shot('ssh')
        one.submit('please touch over-ssh')
        wait_for(lambda: reported(two)[0].get('permissionPrompt'), 'the prompt', one.window)
        time.sleep(1.5)
        one.shot('ssh-asks')
        one.click(*SSH_YES)
        wait_for((project/'over-ssh').exists, 'the approved command', one.window)
        print('PASS: a Conversation over SSH is read, answered and replied to')

        # Its earlier messages come late, when the start of another Conversation is in front.
        wait_for(lambda: reported(two)[0].get('agentStatus') == 'finished', 'the end of the command', one.window)
        for home, name, count in ((two.tmp/'home', 'far', 120), (one.tmp/'home', 'near', 40)):
            history, = (home/'.claude/projects').glob('*/*.jsonl')
            line = next(line for line in map(json.loads, history.read_text().splitlines()) if line['type'] == 'assistant')
            with history.open('a') as out:
                for n in range(count):
                    out.write(json.dumps(line | {'uuid': str(uuid.uuid4()), 'message': line['message'] | {
                        'id': f'msg_{name}{n}', 'content': [{'type': 'text', 'text': f'{name}-{n:04d}'}]}}) + '\n')
        one.says('far-0119')
        stop(one.window)
        one.open()
        time.sleep(3)
        one.click(160, 285)
        one.says('far-0119')
        one.xd('sleep', 2, 'mousemove', 900, 500, 'click', '--repeat', 80, '--delay', 10, 4, 'sleep', '.5')
        one.shot('ssh-top')
        far = two.host_pid()
        pause(far)
        try:
            one.click(*EARLIER)
            one.click(160, 190)
            one.xd('sleep', 2, 'mousemove', 900, 500, 'click', '--repeat', 80, '--delay', 10, 4, 'sleep', '.5')
            one.shot('ssh-other')
            lines = lambda: [one.ink(500, y, 330, 10) for y in range(190, 700, 10)]
            before = lines()
        finally:
            pause(far, False)
        time.sleep(3)
        one.shot('ssh-late')
        assert lines() == before, 'earlier messages of another session move this one'
        print('PASS: earlier messages that come late do not move another Conversation')
    except BaseException:
        desks[0].shot('ssh-failed')
        raise
    finally:
        for desk in desks:
            desk.close()
        server.shutdown()


# In the 1440x900 window.
TOOL = (596, 674)
COMPACTED = (590, 425)
EARLIER = (570, 152)
TAKE_BACK = (1177, 738)
USE_AGAIN = (1117, 738)
NEWEST = (935, 773)
YES = (876, 662)
SSH_YES = (876, 643)
# In the 720x560 window.
STOP = (1128, 860)
SMALL_STOP = (630, 525)
SMALL_YES = (491, 315)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            conversation(desk)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()
        (Path(tmp)/'ssh').mkdir(mode=0o700)
        over_ssh_too(Path(tmp)/'ssh', args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)


if __name__ == '__main__':
    main()
