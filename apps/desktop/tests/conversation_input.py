"""What a person does in the Conversation: questions of every kind and size, words that are typed
after a click on the text, a picture, and earlier messages. The agents are the real Claude and
Codex, with a synthetic home and a model server on this machine.
"""
import argparse
import json
import subprocess as sp
import tempfile
import time
import uuid
from pathlib import Path

from agents import Model, reported
from conversation import Sessions
from pair import stop, wait_for
from workspace import Desk, folders, picture

QUESTION = {'questions': [{'question': 'Which database should the service use?', 'header': 'Database', 'multiSelect': False,
                           'options': [{'label': 'PostgreSQL', 'description': 'Known to the team'},
                                       {'label': 'SQLite', 'description': 'One file, no server'}]}]}
SCRIPT = '''for f in one two three; do
mkdir -p out/$f
touch out/$f/done
touch out/$f/first
touch out/$f/second
touch out/$f/third
touch out/$f/fourth
done
git status --short | head -20
ls out
echo finished'''


def small(desk):
    desk.xd('windowsize', '--sync', desk.windows()[0], 720, 498)


def large(desk):
    desk.xd('windowsize', '--sync', desk.windows()[0], 1440, 900)


def agent(desk, talks, tabs=1, project=None):
    id = talks.begin(tabs, project)
    time.sleep(5)
    talks.switch()
    return id


def questions(desk, talks, project, untrusted):
    claude = agent(desk, talks)
    asked = lambda: talks.info(claude).get('permissionPrompt')
    Model.commands = {
        'askme': ('AskUserQuestion', QUESTION),
        'writebig': ('Write', {'file_path': str(project/'big.py'),
                               'content': '\n'.join(f'line_{n} = "value number {n}"' for n in range(60))}),
        # A variable: Claude offers Yes and No, which both fit into its small terminal.
        'fourlines': ('Bash', {'command': 'f=four\nmkdir made\ntouch made/two\ntouch made/three\ntouch made/five\ntouch made/six\ntouch made/seven\ntouch made/eight\ntouch made/nine\ntouch made/$f', 'description': 'Make a folder'}),
        'sevenlines': ('Bash', {'command': SCRIPT, 'description': 'Make three folders'}),
    }

    def ask(name):
        # The mock answers a question only after a message that has no result of a tool.
        desk.submit(f'go on, {name[1:]}')
        talks.finished(claude, f'go on, {name[1:]}')
        desk.submit(f'please {name}')
        talks.until(asked, name)
        time.sleep(1.5)

    # The Host reports no options for these. One button leads to the place that has them.
    for name, resize, button in (('askme', large, OPEN), ('writebig', large, OPEN), ('sevenlines', small, SMALL_OPEN)):
        resize(desk)
        time.sleep(1)
        ask(name)
        desk.shot(name)
        assert asked()['options'] == [], asked()
        talks.until(lambda: talks.kept(claude).get('chosen'), 'the Conversation')
        desk.click(*button)
        talks.until(lambda: not talks.kept(claude).get('chosen'), f'the Terminal for {name}')
        time.sleep(.5)
        desk.shot(f'{name}-terminal')
        desk.xd('key', 'Escape')
        talks.until(lambda: not asked(), f'the end of {name}')
        talks.switch()
        time.sleep(1)
    desk.shot('stopped')
    assert not (project/'big.py').exists() and not (project/'out').exists()
    print('PASS: a question without options has one button, and it opens the Terminal')

    # Four lines and their question do not fit into a small window. The options do.
    ask('fourlines')
    desk.shot('small-options')
    assert len(asked()['options']) >= 2, asked()
    question = lambda: desk.ink(340, 205, 290, 60)
    before, gate = question(), desk.ink(*SMALL_GATE)
    desk.xd('key', 'Next', 'sleep', '.3')
    desk.shot('small-options-end')
    end = question()
    assert end != before, 'the question does not scroll'
    # A reply of three lines takes room from the question, and gives it back.
    desk.xd('key', 'shift+Return', 'shift+Return', 'sleep', '.5')
    desk.shot('small-options-lines')
    # The card has less around it now. Below the last line is its empty edge.
    assert desk.ink(350, 297, 270, 9) == 0, 'the question went back to its start'
    desk.xd('key', 'BackSpace', 'BackSpace', 'sleep', '.5')
    assert question() == end, 'the question went back to its start'
    # Back from another view, the box still says that the question can be answered here.
    desk.xd('key', 'ctrl+2', 'sleep', 1, 'key', 'ctrl+3', 'sleep', '.5')
    desk.shot('small-options-back')
    assert desk.ink(*SMALL_GATE) == gate, 'the reply box says something else'
    desk.click(*SMALL_YES)
    talks.until((project/'made/four').exists, 'the approved command')
    talks.until(lambda: talks.info(claude).get('agentStatus') == 'finished', 'the end of the command')
    large(desk)
    print('PASS: a long question scrolls in a small window, and its options stay')

    # Codex asks this only about a Git repository.
    sp.run(['git', 'init', '-q', str(untrusted)], check=True)
    # The Host does not always see the question, about once in eight starts. That is not what is
    # looked at here, so another start gets a chance, and the output says so.
    for _ in range(3):
        codex = agent(desk, talks, 2, untrusted)
        try:
            talks.until(lambda: talks.info(codex).get('permissionPrompt'), 'the question about the folder', seconds=8)
            break
        except TimeoutError:
            print('NOTE: the Host did not report the question of Codex about the folder')
    talks.prompt(codex, 'Trust this folder')
    desk.shot('codex-trust')
    assert talks.kept(codex).get('chosen')
    desk.click(*TRUST_OPEN)
    talks.until(lambda: not talks.kept(codex).get('chosen'), 'the Terminal of Codex')
    desk.xd('key', 'Return')
    talks.until(lambda: not talks.info(codex).get('permissionPrompt'), 'the answer in the Terminal')
    print('PASS: the question of Codex about a folder leads to the Terminal too')


def typing(desk, talks):
    claude = agent(desk, talks)
    desk.submit('some words')
    talks.finished(claude, 'some words')
    time.sleep(1.5)
    copied = lambda: sp.check_output(['xclip', '-selection', 'clipboard', '-o'], env=desk.env, timeout=5).decode()
    into = lambda text: sp.run(['xclip', '-selection', 'clipboard', '-i'], input=text.encode(), env=desk.env, check=True, timeout=5)
    double = lambda: desk.xd('mousemove', *WORD, 'sleep', '.4', 'click', '--repeat', 2, '--delay', 60, 1, 'sleep', '.3')
    # A draft with the cursor in its middle.
    desk.xd('type', '--delay', 8, '--', 'ab')
    desk.xd('key', 'Left')
    double()
    desk.shot('selected')
    desk.xd('key', 'ctrl+c', 'sleep', '.3')
    assert copied() == 'words', copied()
    desk.xd('type', '--delay', 8, '--', 'X yz')
    talks.draft(claude, 'aX yzb')
    desk.shot('typed-after-select')
    double()
    into('pasted ')
    desk.xd('key', 'ctrl+v')
    talks.draft(claude, 'aX yzpasted b')
    # Copy, then type, does not lose what is there, and Space is a character too.
    double()
    desk.xd('key', 'space')
    talks.draft(claude, 'aX yzpasted  b')
    print('PASS: what is typed or pasted after a selection goes to the cursor of the reply')

    # AltGr, dead keys and umlauts of a German keyboard.
    desk.xd('key', 'ctrl+a', 'BackSpace')
    sp.run(['setxkbmap', 'de'], env=desk.env, check=True, timeout=10)
    time.sleep(1)
    said = ''
    for keys, text in ((['at'], '@'), (['dead_acute', 'e'], 'é'), (['adiaeresis'], 'ä'), (['EuroSign'], '€'),
                       (['dead_circumflex', 'space'], '^'), (['shift+a'], 'A')):
        double()
        desk.xd('key', *keys, 'sleep', '.2')
        said += text
        talks.draft(claude, said)
    desk.shot('german')
    print('PASS: AltGr and dead keys lose no character')

    # Keys of a button stay with it. The others are text.
    desk.xd('key', 'ctrl+a', 'BackSpace')
    Model.commands = {'lookaround': 'echo one; echo two'}
    desk.submit('lookaround')
    talks.finished(claude, 'lookaround')
    time.sleep(1.5)
    desk.shot('button')
    opened = lambda: desk.ink(540, 448, 290, 180)
    before = opened()
    ring = desk.ink(496, 412, 330, 32)
    for _ in range(6):
        desk.xd('key', 'shift+Tab', 'sleep', '.2')
        if desk.ink(496, 412, 330, 32) != ring:
            break
    desk.xd('key', 'space', 'sleep', '.4')
    during = opened()
    desk.shot('button-open')
    desk.xd('key', 'space', 'sleep', '.4')
    desk.shot('button-closed')
    assert during != before == opened(), (before, during, opened())
    desk.xd('type', '--delay', 8, '--', 'kept')
    talks.draft(claude, 'kept')
    print('PASS: Space presses the button that has the focus, and letters go to the reply')


def pictures(desk, talks):
    claude = agent(desk, talks)
    picture(desk, 'shot.png')
    desk.xd('type', '--delay', 8, '--', 'what is this')
    before = desk.ink(430, 777, 850, 24)
    desk.xd('key', 'ctrl+v', 'sleep', 1)
    desk.shot('picture')
    assert desk.ink(430, 777, 850, 24) > before + 200, 'nothing says why the picture is not there'
    talks.draft(claude, 'what is this')
    print('PASS: a pasted picture says where it goes in')
    # One line says why this stays in the box, also in a small window.
    small(desk)
    desk.xd('key', 'ctrl+v', 'sleep', 1)
    desk.shot('small-picture')
    sp.run(['xclip', '-selection', 'clipboard', '-i'], input=b'too long ' * 2000, env=desk.env, check=True, timeout=5)
    desk.xd('key', 'ctrl+a', 'ctrl+v', 'sleep', 1, 'key', 'Return', 'sleep', 1)
    desk.shot('small-too-long')
    large(desk)
    time.sleep(3)
    desk.shot('too-long')
    assert desk.ink(430, 637, 850, 24) > 200, 'the reason does not stay'
    assert not talks.prompts('too long') and not talks.stands(claude)


def passages(desk, talks, id, texts, mode='a'):
    """Claude's file of the session gets these answers, or only these."""
    session = talks.info(id)['spec']['sessionId']
    history, = (desk.tmp/'home/.claude/projects').glob(f'*/{session}.jsonl')
    # Claude writes its answer there a moment after it shows it.
    answers = lambda: [line for text in history.read_text().splitlines(True) if text.endswith('\n')
                       for line in [json.loads(text)] if line['type'] == 'assistant']
    line = wait_for(answers, 'the answer in the file')[0]
    with history.open(mode) as out:
        for text in texts:
            out.write(json.dumps(line | {'uuid': str(uuid.uuid4()), 'message': line['message'] | {
                'id': f'msg_{uuid.uuid4().hex}', 'content': [{'type': 'text', 'text': text}]}}) + '\n')


def scrolled(desk, talks):
    """The message that was clicked leaves the list, and takes the focus with it."""
    claude = agent(desk, talks)
    desk.submit('some words')
    talks.finished(claude, 'some words')
    some = lambda name, count: [f'{name} {n:04d} ' + 'words to read ' * 20 for n in range(count)]
    passages(desk, talks, claude, some('Passage', 120))
    desk.says('Passage 0119')
    time.sleep(2)
    copied = lambda: sp.check_output(['xclip', '-selection', 'clipboard', '-o'], env=desk.env, timeout=5).decode()

    def select():
        # From the end of the conversation.
        desk.click(700, 827)
        desk.xd('key', 'ctrl+a', 'BackSpace', 'ctrl+End')
        desk.xd('mousemove', 700, 400, 'click', '--repeat', 60, '--delay', 10, 5, 'sleep', '.4')
        desk.xd('click', '--repeat', 2, '--delay', 60, 1, 'sleep', '.4')

    wheel = lambda: desk.xd('click', '--repeat', 30, '--delay', 20, 4)
    select()
    desk.xd('click', 4, 'sleep', '.3', 'key', 'ctrl+c', 'sleep', '.3')
    assert copied() in ('words', 'to', 'read'), 'a message that is still in view keeps its selection'
    for name, leave in (('wheel', wheel),
                        ('pages', lambda: desk.xd('key', *['Prior'] * 4)),
                        ('news', lambda: (passages(desk, talks, claude, some('News', 15)), desk.says('News 0014'))),
                        ('another-thread', lambda: (passages(desk, talks, claude, some('Other', 30), 'w'), desk.says('Other 0029')))):
        select()
        desk.shot(f'{name}-selected')
        leave()
        time.sleep(1)
        desk.xd('type', '--delay', 30, '--', 'hello')
        desk.shot(f'{name}-typed')
        talks.draft(claude, 'hello')
        print(f'PASS: what is typed after the clicked message left the list ({name}) goes to the reply')
    sp.run(['xclip', '-selection', 'clipboard', '-i'], input=b'pasted', env=desk.env, check=True, timeout=5)
    select()
    wheel()
    desk.xd('sleep', '.5', 'key', 'ctrl+v')
    talks.draft(claude, 'pasted')
    select()
    wheel()
    # The menu of projects gets its own Escape.
    desk.click(240, 34)
    desk.xd('key', 'Escape', 'sleep', 2)
    assert talks.kept(claude).get('chosen'), 'Escape for the menu left the Conversation'
    desk.xd('key', 'Escape')
    talks.until(lambda: not talks.kept(claude).get('chosen'), 'the Terminal')
    print('PASS: Ctrl+V and Escape work after it too')


def earlier(desk, talks):
    claude = agent(desk, talks)
    desk.submit('some words')
    talks.finished(claude, 'some words')
    passages(desk, talks, claude, [f'## Passage {n:04d}\n\n' + 'Some words to read. ' * (10 + n % 7 * 25) + '\n\n```\na\nb\n```'
                                   for n in range(1500)])
    desk.says('Passage 1499')
    # A new window loads the last page only.
    stop(desk.window)
    desk.open()
    desk.says('Passage 1499')
    time.sleep(2)
    for n in range(3):
        desk.xd('mousemove', 900, 500, 'click', 1, 'sleep', '.2', 'key', 'Home')
        time.sleep(1)
        desk.shot(f'top-{n}')
        # Lines of different length: they are the same only when nothing moved.
        lines = lambda: [desk.ink(500, y, 330, 10) for y in range(300, 690, 10)]
        before = lines()
        desk.click(570, 144)
        time.sleep(1)
        desk.shot(f'earlier-{n}')
        assert lines() == before, 'the reader is somewhere else'
        desk.xd('key', 'Prior', 'sleep', '.5')
        assert lines() != before, 'nothing came before it'
    print('PASS: earlier messages come above the one that is being read')


# In the 1440x900 window: a word of the first message, and the button of the question.
WORD = (570, 195)
OPEN = (566, 742)
TRUST_OPEN = (590, 384)
# In the 720x498 window.
SMALL_OPEN = (413, 382)
SMALL_YES = (491, 357)
SMALL_GATE = (462, 450, 184, 24)
PARTS = 'questions', 'typing', 'scrolled', 'pictures', 'earlier', 'unsent', 'commands'


def unsent(desk, talks):
    """Text that waits in the agent's own input."""
    claude = agent(desk, talks)
    held = lambda: talks.info(claude).get('inputHeld', False)
    talks.switch()
    desk.xd('type', '--delay', 20, '--', 'an unfinished thought')
    talks.until(held, 'the text in the terminal is known')
    talks.switch()
    desk.shot('unsent')
    desk.submit('/mcp')
    talks.draft(claude, '/mcp')
    time.sleep(1)
    assert not talks.kept(claude).get('replies'), talks.kept(claude)
    small(desk)
    desk.shot('unsent-small')
    large(desk)
    # Claude Code puts it aside.
    talks.switch()
    desk.xd('key', 'ctrl+s')
    talks.until(lambda: not held(), 'the input is free')
    talks.switch()
    desk.shot('unsent-stashed')
    desk.xd('key', 'Return')
    talks.draft(claude, '')
    talks.until(lambda: [reply['stand'] for reply in talks.kept(claude).get('replies', [])] == ['sent'], 'the command is sent')
    # The command opens a menu in the terminal, and after it the text comes back.
    talks.until(lambda: not talks.kept(claude).get('chosen'), 'the terminal')
    time.sleep(1)
    desk.shot('unsent-menu')
    desk.xd('key', 'Escape')
    talks.until(held, 'the text is back after the command')
    talks.switch()
    desk.shot('unsent-back')
    print('PASS: text in the terminal is named and holds a message up, and a stashed one does not')


def commands(desk, talks, project):
    """A skill is completed and stays here. A command with a screen of its own opens the terminal."""
    def skill(folder, name):
        (folder/name).mkdir(parents=True)
        (folder/name/'SKILL.md').write_text(f'---\nname: {name}\ndescription: How to {name} a room\n---\nDo it.\n')
    for name in ('tidy', 'paint', 'measure', 'my-mcp', 'model-railway'):
        skill(desk.tmp/'home/.claude/skills', name)
    skill(project/'.claude/skills', 'tidy-up')
    for n in range(12):
        skill(desk.tmp/'home/.claude/skills', f'zone-{n:02}')
    claude = agent(desk, talks)
    chosen = lambda: talks.kept(claude).get('chosen', False)
    desk.xd('type', '--delay', 40, '--', '/')
    time.sleep(1.5)
    desk.shot('commands-all')
    small(desk)
    time.sleep(.5)
    desk.shot('commands-small')
    large(desk)
    desk.xd('type', '--delay', 40, '--', 'ti')
    time.sleep(.5)
    desk.shot('commands-some')
    desk.xd('key', 'Down', 'sleep', '.2', 'key', 'Down', 'sleep', '.2', 'key', 'Tab')
    talks.draft(claude, '/tidy-up ')
    desk.xd('key', 'ctrl+a', 'BackSpace')
    desk.xd('type', '--delay', 40, '--', '/tid')
    time.sleep(.3)
    desk.xd('key', 'Down', 'sleep', '.2', 'key', 'Return')
    talks.draft(claude, '/tidy ')
    desk.xd('type', '--delay', 20, '--', 'the kitchen')
    desk.xd('key', 'Return')
    talks.finished(claude, 'the kitchen')
    time.sleep(1)
    desk.shot('commands-skill')
    assert chosen(), 'a skill opened the terminal'
    # Escape closes the list, and only then the Conversation.
    desk.xd('type', '--delay', 40, '--', '/pa')
    time.sleep(.5)
    desk.xd('key', 'Escape', 'sleep', '.5')
    desk.shot('commands-closed')
    assert chosen()
    desk.xd('key', 'ctrl+a', 'BackSpace')
    desk.submit('/clear')
    time.sleep(4)
    assert chosen(), '/clear opened the terminal'
    # Enter sends what was typed, also when a skill has it in its name.
    for command in ('/mcp', '/model'):
        desk.submit(command)
        talks.until(lambda: not chosen(), f'the terminal for {command}', seconds=12)
        time.sleep(1)
        desk.shot(f'commands-{command[1:]}')
        assert talks.info(claude).get('ownScreen')
        talks.switch()
        time.sleep(1)
        desk.shot(f'commands-{command[1:]}-back')
        assert chosen(), 'nobody asked for the terminal again'
        talks.switch()
        desk.xd('key', 'Escape')
        talks.until(lambda: not talks.info(claude).get('ownScreen'), 'the screen is closed')
        talks.switch()
        time.sleep(1)
    desk.shot('commands-end')
    print('PASS: skills are completed, and a screen of the agent opens the terminal')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    parser.add_argument('--only', choices=PARTS)
    args = parser.parse_args()
    for part in [args.only] if args.only else PARTS:
        with tempfile.TemporaryDirectory(prefix='o1-', dir='/tmp', ignore_cleanup_errors=True) as tmp:
            desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
            try:
                project, untrusted = folders(desk.tmp, 'riverbank', 'elsewhere')
                talks = Sessions(desk, project)
                desk.open()
                more = {'questions': [project, untrusted], 'commands': [project]}
                globals()[part](desk, talks, *more.get(part, []))
            except BaseException:
                desk.shot(f'{part}-failed')
                raise
            finally:
                desk.close()


if __name__ == '__main__':
    main()
