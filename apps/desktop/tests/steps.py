"""What agents did, as steps of the Conversation: folded between two texts, opened and closed
without losing the place, and reached with the keyboard. A real Claude session gets a longer
history, and a real Codex works with its scripts. A model server on this machine answers both.
"""
import argparse
import json
import tempfile
import time
import uuid
from datetime import datetime, timedelta, timezone
from pathlib import Path

from agents import Model
from conversation import Sessions
from workspace import Desk, folders

TESTS = ''' RUN  tests

 ok axis (12 tests) 84 ms
 ok points (18 tests) 126 ms
 ok zoom (9 tests) 63 ms
 ok legend (6 tests) 42 ms
 ok colors (4 tests) 28 ms
 ok export (7 tests) 49 ms
 failed week (8 tests | 1 failed) 212 ms
   keeps the highest tide of each day

AssertionError: expected 4.1 to be 4.6

- Expected
+ Received

- 4.6
+ 4.1

 week.test.ts:41:27

 Test files  1 failed | 6 passed (7)'''
CAUSE = '''The cause is in `src/chart/points.ts`. Each zoom step picks **other** points, so a high tide that was drawn before can be missing after it.

```ts
const step = Math.ceil(points.length / width);
return points.filter((_, i) => i % step === 0);
```

I'll keep the highest and the lowest point of every step instead.'''
ANSWER = '''The chart does not jump any more. It now keeps the highest and lowest tide at every zoom step.

| Zoom | Points before | Points now | Highest tide |
|---|---|---|---|
| Day | 96 | 96 | 4.6 m |
| Week | 84 | 168 | 4.6 m |

All 64 tests pass. The week view had the same fault, so I fixed it too.'''
LAST = '''The wind chart is steady too, and both exports work.

- **Zoom:** each step keeps its strongest wind, with its own direction.
- **Export:** it failed when no chart was open, because it had no size.

Should I add a test for the export?'''


def history(root):
    """A person's text, an agent's text, or a tool with its input, its output and whether it failed."""
    def read(path):
        return 'Read', {'file_path': f'{root}/{path}'}, '\n'.join(f'{n:6}\tline {n} of {path}' for n in range(1, 24)), False

    def edit(path, old, new):
        return 'Edit', {'file_path': f'{root}/{path}', 'old_string': old, 'new_string': new}, 'The file has been updated.', False

    def run(command, about, out, failed=False):
        return 'Bash', {'command': command, 'description': about}, out, failed

    def search(words, out):
        return 'Grep', {'pattern': words, 'path': f'{root}/src'}, out, False
    passed = ' Test files  7 passed (7)\n      Tests  64 passed (64)'
    wind = 'points.filter((_, i) => i % step === 0)', 'strongest(points, step)'
    return [
        ('user', 'The tide chart jumps when I zoom in. Find out why and fix it, but keep the look.'),
        ('agent', "I'll look at how the chart picks its points first."),
        search('samplePoints', 'src/chart/points.ts:14\nsrc/chart/zoom.ts:31'),
        read('src/chart/points.ts'), read('src/chart/zoom.ts'), read('src/chart/week.ts'),
        run('git log --oneline -5 -- src/chart', 'Show the last changes of the chart', '4be1c20 Week view\n19aa7d3 Zoom'),
        ('agent', CAUSE),
        edit('src/chart/points.ts', 'const a = 1;\nreturn points.filter((_, i) => i % step === 0);\nend', 'const a = 1;\nreturn groups(points, step).flatMap(highAndLow);\nend'),
        edit('src/chart/zoom.ts', 'draw(samplePoints(all, width));', 'draw(samplePoints(all, width * scale));'),
        run(f'cd {root} && npm test', 'Run all tests', TESTS, True),
        read('src/chart/week.ts'),
        edit('src/chart/week.ts', 'const high = day[0].level;', 'const high = Math.max(...day.map((p) => p.level));'),
        run('npm test', 'Run all tests', passed),
        ('agent', ANSWER),
        ('user', 'Good. Do the same for the wind chart, and check that the export still works.'),
        ('agent', "The wind chart has its own code. I'll compare the two before I change it."),
        run('ls src/wind', 'List the wind chart', 'arrows.ts\nchart.ts\nexport.ts'),
        read('src/wind/chart.ts'), read('src/wind/arrows.ts'), read('src/wind/scale.ts'), read('src/wind/export.ts'),
        search('exportImage', 'src/wind/export.ts:8\nsrc/chart/export.ts:8'),
        ('WebFetch', {'url': 'https://example.test/docs/canvas/arrows', 'prompt': 'How are arrows drawn?'}, 'From their middle.', False),
        ('Agent', {'description': 'Compare both charts', 'prompt': 'Compare them'}, 'Only the arrows are different.', False),
        ('agent', 'Wind has a direction too, so I keep the strongest wind of each step.'),
        edit('src/wind/chart.ts', *wind), edit('src/wind/arrows.ts', *wind), edit('src/wind/scale.ts', *wind),
        ('Write', {'file_path': f'{root}/src/wind/strongest.ts', 'content': 'export function strongest(points: Wind[], step: number) {\n  return groups(points, step).map(top);\n}\n'}, 'File created.', False),
        run('npx tsc --noEmit', 'Check the types', ''),
        run('npm run export -- wind week.png', 'Export the wind chart', 'Error: canvas is empty (0 x 0)\n    at exportImage (src/wind/export.ts:19:11)', True),
        read('scripts/export.ts'),
        edit('src/wind/export.ts', 'const size = view.size;', 'const size = view.size ?? DEFAULT_SIZE;'),
        run('npm run export -- wind week.png', 'Export the wind chart', 'week.png 1200 x 480'),
        run('npm test', 'Run all tests', passed),
        ('agent', LAST),
    ]


def many(root):
    """One group that is much higher than the window. An early step failed."""
    steps = [('Bash', {'command': f'git mv old/{n}.ts src/{n}.ts', 'description': f'Move file {n}'},
              'fatal: bad source' if n == 3 else '', n == 3) for n in range(80)]
    return [('user', 'Move the old files.'), *steps, ('agent', 'All old files have a new place.')]


def tell(file, told):
    """Write the history below what Claude wrote itself."""
    lines = list(map(json.loads, file.read_text().splitlines()))
    said = next(line for line in lines if line['type'] == 'assistant')
    asked = next(line for line in lines if line['type'] == 'user')
    at = datetime.now(timezone.utc) - timedelta(minutes=20)
    # Each line names the one before it.
    chain = [next(line['uuid'] for line in reversed(lines) if line['type'] == 'assistant')]
    once = uuid.uuid4().hex[:8]
    with file.open('a') as out:
        for n, (kind, *rest) in enumerate(told):
            at += timedelta(seconds=20)
            stamp = {'timestamp': at.isoformat(timespec='milliseconds').replace('+00:00', 'Z')}

            def write(line, content):
                chain.append(str(uuid.uuid4()))
                out.write(json.dumps(line | stamp | {'parentUuid': chain[-2], 'uuid': chain[-1], 'message': line['message'] | {
                    'content': content} | ({'id': f'msg_{once}{n}'} if line is said else {})}) + '\n')
            if kind == 'user':
                write(asked, rest[0])
            elif kind == 'agent':
                write(said, [{'type': 'text', 'text': rest[0]}])
            else:
                given, output, failed = rest
                write(said, [{'type': 'tool_use', 'id': f'told_{once}{n}', 'name': kind, 'input': given}])
                write(asked, [{'type': 'tool_result', 'tool_use_id': f'told_{once}{n}', 'content': output, 'is_error': failed}])


# In the 1280x880 window: what is above the last group, and the failed test after Home.
ABOVE = (480, 270, 640, 220)
FAILED_TEST = (600, 695)
# Right of the icons, which are not drawn the same each time.
VIEW, RESULT = (480, 110, 640, 560), (470, 280, 640, 200)
MANY, MANY_ABOVE, MANY_CLOSE = (600, 598), (480, 480, 640, 90), (600, 653)
CODEX_EDIT = (600, 252)


def size(desk, width, height):
    desk.xd('windowsize', '--sync', desk.windows()[0], width, height)
    time.sleep(.8)


def claude(desk, talks, project):
    (project/'.claude').mkdir()
    (project/'.claude/settings.local.json').write_text(json.dumps({'permissions': {'allow': ['Bash(sleep:*)']}}))
    Model.commands = {'go on and wait': ('Bash', {'command': 'sleep 14', 'description': 'Put it on the test page'})}
    id = talks.begin(1)
    time.sleep(5)
    talks.switch()
    desk.submit('hello')
    talks.finished(id, 'hello')
    session = talks.info(id)['spec']['sessionId']
    file, = (desk.tmp/'home/.claude/projects').glob(f'*/{session}.jsonl')
    # Claude can write its answer after it said that it has finished.
    talks.until(lambda: '"type":"assistant"' in file.read_text(), 'the answer in the file of the session')
    tell(file, history(project))
    desk.says('Should I add a test for the export?')
    time.sleep(1)
    for width, height in ((720, 880), (1280, 880)):
        size(desk, width, height)
        desk.shot(f'end-{width}')
        assert not talks.info(id).get('ownScreen'), 'an agent that draws itself again shows no screen of its own'
        desk.xd('key', 'Prior', 'sleep', '.5')
        desk.shot(f'up-{width}')
        desk.xd('key', 'Home', 'sleep', '.8')
        desk.shot(f'start-{width}')
        desk.xd('key', 'End', 'sleep', '.5')
    # The message before is not loaded yet.
    desk.xd('key', 'alt+Up', 'sleep', 1)
    desk.shot('own-1')
    first = desk.ink(*VIEW)
    desk.xd('key', 'alt+Up', 'sleep', 1)
    desk.shot('own-2')
    assert desk.ink(*VIEW) != first, 'Alt+Up stops at the first message it finds'
    desk.xd('key', 'alt+Down', 'sleep', '.5')
    desk.shot('own-3')
    assert desk.ink(*VIEW) == first, 'Alt+Down goes to another message'
    print('PASS: Alt+Up and Alt+Down go from one own message to the next')
    # The last group, with the keyboard. What is above it stays where it is.
    desk.xd('key', 'End', 'sleep', '.5', 'key', *['shift+Tab'] * 3, 'sleep', '.5')
    desk.shot('focus')
    above = desk.ink(*ABOVE)
    desk.xd('key', 'Return', 'sleep', '.5')
    desk.shot('focus-open')
    assert desk.ink(*ABOVE) == above, 'opening a group moves it'
    # Its first change, and the command that failed.
    desk.xd('key', 'Tab', 'Return', 'sleep', '.5')
    desk.shot('change')
    assert desk.ink(*ABOVE) == above, 'opening a step moves it'
    desk.xd('key', 'Return', *['Tab'] * 5, 'Return', 'sleep', '.5')
    desk.shot('failed-step')
    desk.xd('key', 'Return', *['Tab'] * 5, 'sleep', '.5')
    desk.shot('close')
    desk.xd('key', 'Return', 'sleep', '.5')
    desk.shot('closed')
    print('PASS: a group and its steps open and close with the keyboard, and nothing above them moves')
    # The start of a long result, and all of it.
    desk.xd('key', 'Home', 'sleep', '.8')
    before = desk.ink(*RESULT)
    desk.click(*FAILED_TEST)
    desk.xd('sleep', '.5')
    desk.shot('long-result')
    assert desk.ink(*RESULT) != before, 'the failed step does not open in view'
    # Eighty steps in one group: from its end back to where it began.
    tell(file, many(project))
    desk.says('All old files have a new place.')
    time.sleep(1)
    desk.xd('key', 'End', 'sleep', '.5')
    desk.shot('many')
    assert desk.ink(*MANY_ABOVE) > 300, 'the window is nearly empty after a long turn'
    head = desk.ink(*MANY_ABOVE)
    desk.click(*MANY)
    desk.shot('many-open')
    assert desk.ink(*MANY_ABOVE) == head, 'opening a long group moves it'
    desk.xd('key', 'End', 'sleep', '.5')
    desk.shot('many-end')
    desk.click(*MANY_CLOSE)
    desk.xd('sleep', '.5')
    desk.shot('many-closed')
    desk.xd('key', 'End', 'sleep', '.5')
    assert desk.ink(*MANY_ABOVE) == head, 'the long group does not close'
    print('PASS: a group of eighty steps opens and closes in its place')
    desk.submit('go on and wait')
    talks.until(lambda: talks.info(id).get('agentStatus') == 'working', 'work')
    time.sleep(3)
    desk.shot('runs')
    talks.finished(id, 'go on and wait')
    time.sleep(1)
    desk.submit('please touch made-here')
    talks.prompt(id, 'touch made-here')
    desk.shot('asks')
    return id


PATCH = '''*** Begin Patch
*** Update File: src/a.txt
@@
 one
-two
+TWO
 three
*** Add File: src/new.txt
+hello
+world
*** End Patch'''
SCRIPTS = {
    'edits it': f'const p = {json.dumps(PATCH)};\ntext(await tools.apply_patch(p));',
    'breaks it': 'const r = await tools.exec_command({cmd:"cat missing.txt",yield_time_ms:10000}); text(r.output);',
    'looks for it': 'const [a,b] = await Promise.all([tools.exec_command({cmd:"rg -n zzz src"}),tools.exec_command({cmd:`rg -n TWO src`})]); text(a.output+b.output);',
    'counts it': 'const r = await tools.exec_command({cmd:"seq 1 40"}); text(r.output); text(`exit_code=${r.exit_code}`);',
}


def codex(desk, talks, project):
    """Its models run commands and edits from scripts. The Conversation shows what is in them."""
    models = Path.home()/'.codex/models_cache.json'
    if not models.exists():
        return print('NOTE: this computer has no list of the models of Codex, so its scripts are not tested')
    catalog = desk.tmp/'models.json'
    catalog.write_text(json.dumps({'models': json.loads(models.read_text())['models']}))
    model = next(it['slug'] for it in json.loads(catalog.read_text())['models'] if it.get('tool_mode') == 'code_mode_only')
    config = desk.tmp/'home/.codex/config.toml'
    config.write_text(f'model_catalog_json = "{catalog}"\napproval_policy = "never"\nsandbox_mode = "danger-full-access"\n'
                      + config.read_text().replace('model = "mock-1"', f'model = "{model}"'))
    (project/'src').mkdir(exist_ok=True)
    (project/'src/a.txt').write_text('one\ntwo\nthree\nfour\n')
    Model.commands = {words: ('exec', script) for words, script in SCRIPTS.items()}
    id = talks.begin(2)
    time.sleep(5)
    talks.switch()
    for words in SCRIPTS:
        desk.submit(f'please, it {words}')
        # Once with the prompt, and once with what the script printed.
        talks.finished(id, f'it {words}', 2)
        time.sleep(.5)
    time.sleep(1)
    desk.shot('codex')
    desk.xd('key', *['shift+Tab'] * 3, 'Return', 'sleep', '.5')
    desk.shot('codex-open')
    desk.xd('key', 'End', 'sleep', '.5', 'key', 'Home', 'sleep', '.8')
    desk.click(*CODEX_EDIT)
    desk.shot('codex-change')
    assert (project/'src/a.txt').read_text().startswith('one\nTWO'), 'the change was not made'


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('viewer', type=Path)
    parser.add_argument('daemon', type=Path)
    parser.add_argument('--shots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='o1-', dir=Path('/tmp').resolve(), ignore_cleanup_errors=True) as tmp:
        desk = Desk(Path(tmp), args.viewer.resolve(strict=True), args.daemon.resolve(strict=True), args.shots)
        try:
            project, = folders(desk.tmp, 'riverbank')
            talks = Sessions(desk, project)
            desk.open()
            claude(desk, talks, project)
            # A prompt that is open would wait for ever.
            desk.xd('key', 'ctrl+shift+m', 'sleep', '.5', 'key', 'Escape', 'sleep', 1)
            codex(desk, talks, project)
        except BaseException:
            desk.shot('failed')
            raise
        finally:
            desk.close()


if __name__ == '__main__':
    main()
