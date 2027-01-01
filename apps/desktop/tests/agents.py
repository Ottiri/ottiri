"""The real Claude, Codex and Pi CLIs in the workspace window, with a synthetic home.

A model server on this machine answers them. No account, credential or remote service is used.
"""
import argparse
import json
import re
import signal
import struct
import subprocess as sp
import tempfile
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from endpoint import WINDOWS, connect
from pair import stop, wait_for
from workspace import Desk, folders, picture


class Model(BaseHTTPRequestHandler):
    """Answers the last prompt. `slow` takes a while; `touch FILE` asks to run that command."""
    prompts = []
    # The last request with a prompt, as it came.
    asked = ''
    images = 0
    # What the tools answered.
    results = []
    # What to run for a prompt that holds one of these words.
    commands = {}
    # What to say to a prompt that holds one of these words.
    answers = {}

    def log_message(self, *_):
        pass

    def do_HEAD(self):
        self.send_response(200)
        self.end_headers()

    def do_GET(self):
        self.reply('application/json', b'{"data":[],"models":[]}')

    def reply(self, kind, body):
        self.send_response(200)
        self.send_header('Content-Type', kind)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        data = self.rfile.read(int(self.headers.get('Content-Length') or 0))
        if self.path.split('?')[0].endswith('/count_tokens'):
            return self.reply('application/json', b'{"input_tokens":9}')
        try:
            asked = json.loads(data)
        except ValueError:
            return self.reply('application/json', b'{}')
        items = asked.get('messages') or asked.get('input') or []
        if not isinstance(items, list) or not items:
            return self.reply('application/json', b'{}')
        # Everything since the last answer: agents add messages of their own after the prompt.
        blocks = []
        for item in reversed(items):
            if item.get('role') == 'assistant' or item.get('type') == 'reasoning':
                break
            content = item.get('content') or []
            blocks += [{'type': 'text', 'text': content}] if isinstance(content, str) else content
        text = ' '.join(block.get('text', '') for block in blocks if isinstance(block, dict))
        ran = any(block.get('type') == 'tool_result' for block in blocks if isinstance(block, dict))
        tools = asked.get('tools') or next((item['tools'] for item in items if item.get('type') == 'additional_tools'), None)
        Model.results += [json.dumps(block.get('content')) for block in blocks
                          if isinstance(block, dict) and block.get('type') == 'tool_result']
        if tools:
            Model.asked = data.decode()
            Model.prompts.append(text)
        # A session is named after what it was first asked: that is not a word for the model.
        text = re.sub(r'(From Ottiri Terminal) "[^"\n]*"', r'\1', text)
        Model.images += any(block.get('type') == 'image' for block in blocks if isinstance(block, dict))
        if 'slow' in text and tools:
            time.sleep(5)
        ran = ran or items[-1].get('type') in ('function_call_output', 'custom_tool_call_output')
        # Codex's own instructions hold the word too.
        wanted = 'touch ' in text and 'messages' in asked
        command = text[text.index('touch '):].split('\n')[0] if wanted else None
        command = next((run for word, run in Model.commands.items() if word in text), command)
        command = command if tools and not ran else None
        print('model:', self.path, bool(tools), ran, command, text[-80:].replace('\n', ' '), flush=True)
        answer = 'mock answer number %d' % len(Model.prompts)
        answer = next((said for word, said in Model.answers.items() if word in text), answer)
        # What to say after a tool answered.
        answer = Model.answers.get('after a tool', answer) if ran and tools else answer
        # An answer can name the Artifact that a tool made.
        links = re.findall(r'https://ottiri\.com/artifact/[0-9a-f-]{36}', data.decode())
        answer = answer.replace('{link}', links[-1] if links else 'no link')
        answer = answer.replace('{id}', links[-1][-36:] if links else 'no id')
        # A script of Codex is a text.
        if isinstance(command, tuple) and isinstance(command[1], dict):
            command = self.tool(tools, *command)
        try:
            if self.path.split('?')[0].endswith('/responses'):
                self.answer_responses(answer, command)
            else:
                self.answer_messages(answer, command, asked)
        except (BrokenPipeError, ConnectionResetError):
            pass

    @staticmethod
    def tool(tools, name, given):
        """Each agent gives the tools of an MCP server names of its own."""
        for tool in tools:
            for one in tool.get('tools', [tool]):
                if (one.get('name') or '').endswith(name):
                    return one['name'], given, tool['name'] if 'tools' in tool else None
        print('no such tool:', name, [tool.get('name') for tool in tools], flush=True)
        return name, given, None

    def events(self, events):
        body = ''.join(f'event: {event["type"]}\ndata: {json.dumps(event)}\n\n' for event in events)
        self.reply('text/event-stream', body.encode())

    def answer_responses(self, answer, command):
        item = {'type': 'message', 'id': 'm1', 'role': 'assistant', 'status': 'completed',
                'content': [{'type': 'output_text', 'text': answer, 'annotations': []}]}
        if isinstance(command, tuple) and isinstance(command[1], str):
            item = {'type': 'custom_tool_call', 'id': 'f1', 'call_id': f'c{len(Model.prompts)}', 'name': command[0],
                    'input': command[1], 'status': 'completed'}
        elif isinstance(command, tuple):
            name, given, space = command
            item = {'type': 'function_call', 'id': 'f1', 'call_id': f'c{len(Model.prompts)}', 'name': name,
                    'arguments': json.dumps(given)} | ({'namespace': space} if space else {})
        elif command:
            item = {'type': 'function_call', 'id': 'f1', 'call_id': f'c{len(Model.prompts)}', 'name': 'exec_command',
                    'arguments': json.dumps({'cmd': command, 'sandbox_permissions': 'require_escalated',
                                             'justification': 'Run it?'})}
        usage = {'input_tokens': 9, 'output_tokens': 9, 'total_tokens': 18,
                 'input_tokens_details': {'cached_tokens': 0}, 'output_tokens_details': {'reasoning_tokens': 0}}
        done = {'id': 'r1', 'object': 'response', 'status': 'completed', 'output': [item], 'usage': usage}
        self.events([{'type': 'response.created', 'response': {'id': 'r1', 'status': 'in_progress'}},
                     {'type': 'response.output_item.done', 'output_index': 0, 'item': item},
                     {'type': 'response.completed', 'response': done}])

    def answer_messages(self, answer, command, asked):
        block, delta, reason = {'type': 'text', 'text': ''}, {'type': 'text_delta', 'text': answer}, 'end_turn'
        if command:
            # A command, or another tool with its input.
            name, given = command[:2] if isinstance(command, tuple) else ('Bash', {'command': command, 'description': 'Make a file'})
            block = {'type': 'tool_use', 'id': f'toolu_{len(Model.prompts)}', 'name': name, 'input': {}}
            given = json.dumps(given)
            delta, reason = {'type': 'input_json_delta', 'partial_json': given}, 'tool_use'
        message = {'id': f'msg_{len(Model.prompts)}', 'type': 'message', 'role': 'assistant', 'model': asked.get('model', 'mock'),
                   'content': [], 'stop_reason': None, 'stop_sequence': None,
                   'usage': {'input_tokens': 9, 'output_tokens': 1}}
        if not asked.get('stream'):
            return self.reply('application/json', json.dumps(
                message | {'content': [{'type': 'text', 'text': answer}], 'stop_reason': 'end_turn'}).encode())
        self.events([{'type': 'message_start', 'message': message},
                     {'type': 'content_block_start', 'index': 0, 'content_block': block},
                     {'type': 'content_block_delta', 'index': 0, 'delta': delta},
                     {'type': 'content_block_stop', 'index': 0},
                     {'type': 'message_delta', 'delta': {'stop_reason': reason, 'stop_sequence': None},
                      'usage': {'output_tokens': 9}},
                     {'type': 'message_stop'}])


def reported(desk, wanted='terminals', field='list', first=None):
    """What the Host says over its own socket. By default: the sessions it lists now,
    in the order of the window. `first`: a message to it before that."""
    with connect(desk.profile/'xdg/runtime/ottirid.sock', 10) as link:
        hello = json.dumps({'t': 'hello', 'protocol': {'min': 1, 'max': 1}, 'version': 'test',
                            'capabilities': []}).encode()
        link.sendall(struct.pack('>IB', len(hello) + 1, KIND_JSON) + hello)
        if first:
            first = json.dumps(first).encode()
            link.sendall(struct.pack('>IB', len(first) + 1, KIND_JSON) + first)
        stream = link.makefile('rb')
        while True:
            size, kind = struct.unpack('>IB', stream.read(5))
            body = stream.read(size - 1)
            if kind == KIND_JSON:
                message = json.loads(body)
                if message['t'] == wanted and field == 'list':
                    return sorted(message[field], key=lambda info: (info['createdAtMs'], info['terminal']))
                if message['t'] == wanted:
                    return message[field]


KIND_JSON = 0
# In the 1440x900 window: the first answer in the Inbox.
YES = (938, 371)


def configure(home, project, port, sandbox='sandbox = "unelevated"'):
    """`sandbox`: Codex asks on Windows how to set it up, when this is empty."""
    url = f'http://127.0.0.1:{port}'
    key = 'mock-key-for-local-tests-only'
    (home/'.claude').mkdir()
    (home/'.claude/settings.json').write_text(json.dumps(
        # Without disableAutoMode the CLI (2.1.358) asks at start whether to make auto mode the default.
        {'theme': 'dark', 'permissions': {'defaultMode': 'default', 'disableAutoMode': 'disable'}}))
    (home/'.claude.json').write_text(json.dumps({
        'hasCompletedOnboarding': True, 'theme': 'dark', 'autoUpdates': False,
        'customApiKeyResponses': {'approved': [key[-20:]], 'rejected': []},
        'projects': {Path(project).as_posix(): {'hasTrustDialogAccepted': True, 'hasCompletedProjectOnboarding': True}}}))
    (home/'.codex').mkdir()
    (home/'.codex/config.toml').write_text(f'''
model = "mock"
model_provider = "mock"
check_for_update_on_startup = false
[windows]
{sandbox}
[model_providers.mock]
name = "mock"
base_url = "{url}/v1"
wire_api = "responses"
[projects.{json.dumps(str(Path(project)))}]
trust_level = "trusted"
''')
    (home/'.pi/agent').mkdir(parents=True)
    (home/'.pi/agent/models.json').write_text(json.dumps({'providers': {'mock': {
        'baseUrl': url, 'api': 'anthropic-messages', 'apiKey': 'mock', 'models': [{'id': 'mock'}]}}}))
    (home/'.pi/agent/settings.json').write_text(json.dumps({'defaultProvider': 'mock', 'defaultModel': 'mock',
                                                                  # A short conversation can be compacted, a very short one not.
                                                                  'compaction': {'keepRecentTokens': 200}}))
    return {'ANTHROPIC_BASE_URL': url, 'ANTHROPIC_API_KEY': key, 'DISABLE_AUTOUPDATER': '1',
            'CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC': '1', 'PI_OFFLINE': '1',
            # On Windows it asks the system for the home and not the environment.
            **({'CODEX_HOME': str(home/'.codex')} if WINDOWS else {})}


def agents(desk):
    project, = folders(desk.tmp, 'riverbank')
    server = ThreadingHTTPServer(('127.0.0.1', 0), Model)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    desk.env |= configure(desk.tmp/'home', project, server.server_port)
    desk.command.insert(1, '--user-shell-env')
    desk.open()

    def status(id):
        return next((info.get('agentStatus') for info in reported(desk) if info['terminal'] == id), None)

    def until(id, wanted, what):
        try:
            wait_for(lambda: status(id) == wanted, what, desk.window)
        except BaseException:
            desk.shot('failed')
            raise

    def begin(steps, enter=()):
        before = {info['terminal'] for info in reported(desk)}
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', *['Tab'] * (steps + 1), 'space')
        for step in enter:
            step()
        desk.xd('key', 'Return')
        wait_for(lambda: len(reported(desk)) == len(before) + 1, 'new agent session', desk.window)
        return next(info for info in reported(desk) if info['terminal'] not in before)['terminal']

    # An image is attached, not only named. A new session of its own, ended again.
    id = begin(1)
    time.sleep(5)
    picture(desk, 'shot.png')
    desk.xd('key', 'ctrl+v', 'sleep', '2')
    desk.submit('what is this')
    time.sleep(.3)
    desk.shot('claude-image')
    until(id, 'finished', 'claude read the image')
    assert Model.images, 'claude got a path instead of an image'
    desk.xd('key', 'ctrl+shift+w', 'sleep', '.3', 'key', 'Tab', 'Return')
    wait_for(lambda: not reported(desk), 'end', desk.window)
    print('PASS: a pasted image is attached to the prompt of Claude')

    ids = {}
    for steps, agent in enumerate(('claude', 'codex', 'pi'), 1):
        id = ids[agent] = begin(steps)
        time.sleep(5)
        desk.shot(f'{agent}-started')
        desk.xd('type', '--delay', 8, '--', f'slow question for {agent}')
        desk.xd('sleep', '.3', 'key', 'shift+Return', 'sleep', '.3')
        desk.xd('type', '--delay', 8, '--', f'second line for {agent}')
        time.sleep(.5)
        desk.shot(f'{agent}-lines')
        assert status(id) != 'working', f'Shift+Enter sent the prompt of {agent}'
        desk.xd('key', 'Return', 'sleep', '.3')
        desk.xd('key', 'Return')
        until(id, 'working', f'{agent} working')
        desk.shot(f'{agent}-working')
        until(id, 'finished', f'{agent} finished')
        desk.shot(f'{agent}-finished')
        assert any(f'question for {agent}\nsecond line for {agent}' in prompt for prompt in Model.prompts), Model.prompts
        print(f'PASS: {agent} reports working and finished')

    def listed(id):
        return next(info for info in reported(desk) if info['terminal'] == id)

    def show(id):
        """Select a session by its row. One Host: its rows start below the Host's."""
        for row in range(3):
            desk.click(150, 190 + 56 * row)
            token = f'probe{time.monotonic_ns()}'
            desk.xd('type', '--delay', 8, '--', token)
            time.sleep(.4)
            desk.xd('key', *['BackSpace'] * len(token))
            if row == [info['terminal'] for info in reported(desk)].index(id):
                return

    show(ids['claude'])
    desk.submit('please touch made-by-claude')
    until(ids['claude'], 'needs-you', 'claude asks for permission')
    wait_for(lambda: 'touch made-by-claude' in (listed(ids['claude']).get('permissionPrompt') or {}).get('text', ''), 'the prompt itself', desk.window)
    desk.shot('claude-asks')
    assert not (project/'made-by-claude').exists()
    desk.xd('key', 'Return')
    wait_for((project/'made-by-claude').exists, 'the approved command', desk.window)
    until(ids['claude'], 'finished', 'claude finished')
    print('PASS: a permission prompt is reported, answered in the terminal and then runs')

    desk.submit('please touch made-in-inbox')
    until(ids['claude'], 'needs-you', 'claude asks again')
    wait_for(lambda: 'touch made-in-inbox' in (listed(ids['claude']).get('permissionPrompt') or {}).get('text', ''), 'the prompt itself', desk.window)
    desk.xd('key', 'ctrl+1')
    desk.shot('board')
    desk.xd('key', 'ctrl+2')
    desk.shot('inbox')
    desk.xd('type', '--delay', 8, '--', '4')
    # The window takes no answer in the first 0.6 s that a question is shown.
    time.sleep(1)
    assert status(ids['claude']) == 'needs-you', 'keys typed in the Inbox must not reach a terminal'
    desk.click(*YES)
    wait_for((project/'made-in-inbox').exists, 'the command approved in the Inbox', desk.window)
    until(ids['claude'], 'finished', 'claude finished')
    desk.shot('inbox-after')
    desk.xd('key', 'ctrl+3')
    time.sleep(.5)
    print('PASS: a prompt is answered from the Inbox')

    desk.rename('Reconnect work')
    wait_for(lambda: listed(ids['claude'])['meta'].get('customTitle') == 'Reconnect work', 'new name', desk.window)
    print('PASS: a session is renamed')

    # The Host stops and starts again. Each agent continues its own session.
    before = {agent: listed(id) for agent, id in ids.items()}
    assert all(info['spec'].get('sessionId') for info in before.values()), before
    desk.signal_host(signal.SIGTERM)
    time.sleep(3)
    again = sp.Popen([str(desk.daemon), *desk.command[1:], 'serve'], env=desk.env, cwd=desk.tmp,
                     stdout=sp.DEVNULL, stderr=sp.DEVNULL)
    try:
        time.sleep(8)
        desk.shot('restarted')
        for agent, id in ids.items():
            info = listed(id)
            assert info['spec']['sessionId'] == before[agent]['spec']['sessionId'], agent
            assert info['pid'] != before[agent]['pid'] and info.get('exitCode') is None, info
        print('PASS: a Host restart continues the same three agent sessions')

        # End Claude's session, then continue it from the project's history.
        show(ids['claude'])
        session = before['claude']['spec']['sessionId']
        desk.xd('key', 'ctrl+shift+w', 'sleep', '.3', 'key', 'Tab', 'Return')
        wait_for(lambda: len(reported(desk)) == 2, 'end', desk.window)
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1, 'key', 'Tab', 'Tab', 'space', 'sleep', '.5')
        desk.shot('history')

        def resume(tabs):
            # Tab goes from the folder over the project, Claude, Codex, Pi, Shell and Start new to the latest one.
            desk.xd('key', *['Tab'] * tabs, 'Return')

        resume(5)
        wait_for(lambda: len(reported(desk)) == 3, 'continued session', desk.window)
        time.sleep(5)
        desk.shot('continued')
        info, = (info for info in reported(desk) if info['spec'].get('sessionId') == session)
        # Once more, now that it runs: the window shows it and nothing starts.
        desk.xd('key', 'ctrl+Page_Down', 'sleep', '.3', 'key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1)
        resume(7)
        time.sleep(2)
        assert len(reported(desk)) == 3, 'one session must not run twice'
        desk.submit('question after continuing')
        time.sleep(.3)
        until(info['terminal'], 'finished', 'the continued session answers')
        assert any('question after continuing' in prompt for prompt in Model.prompts)
        print('PASS: an ended session continues from history, and never runs twice')

        # A session of another program, from a moment ago.
        history, = (desk.tmp/'home/.claude/projects').glob(f'*/{session}.jsonl')
        other = str(uuid.uuid4())
        time.sleep(1)
        now = time.strftime('%Y-%m-%dT%H:%M:%S.000Z', time.gmtime())
        lines = [json.loads(line) for line in history.read_text().replace(session, other).splitlines()]
        history.with_name(f'{other}.jsonl').write_text(''.join(
            json.dumps(line | ({'timestamp': now} if 'timestamp' in line else {})) + '\n' for line in lines))
        desk.xd('key', 'ctrl+shift+t', 'sleep', '.5', 'key', 'ctrl+a')
        desk.xd('type', '--delay', 8, '--', project)
        desk.xd('sleep', 1)
        resume(7)
        time.sleep(2)
        desk.shot('other-program')
        assert len(reported(desk)) == 3, 'it started without a warning'
        desk.xd('key', 'Return')
        wait_for(lambda: len(reported(desk)) == 4, 'continued after the warning', desk.window)
        assert any(info['spec'].get('sessionId') == other for info in reported(desk))
        print('PASS: a session another program may still have open starts only after a warning')
        return again
    except BaseException:
        stop(again)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            stop(agents(desk))
        finally:
            desk.close()


if __name__ == '__main__':
    main()
